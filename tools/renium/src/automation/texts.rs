//! `rbx sg --untranslated`: the texts players read that no LocalizationTable
//! has, as the Source of the entry each needs.
use std::collections::HashMap;
use std::path::Path;
use std::sync::LazyLock;

use anyhow::Result;
use full_moon::ast::{self, BinOp, Expression};
use full_moon::node::Node;
use full_moon::tokenizer::{StringLiteralQuoteType, TokenReference, TokenType};
use full_moon::visitors::Visitor;
use rayon::prelude::*;
use regex::Regex;
use serde_json::{Value, json};

use super::Failure;
use super::luau_names::bytes;
use super::requires::linked;
use super::tools::{Scopes, ScriptMapping, failure};
use crate::bytecode::store_index::StoreIndex;
use crate::cli::ScriptGrepArgs;
use crate::project::localization;
use crate::project::storage::{service_of_store, stores_beside};
use crate::settings::bytecode::SettingsBytecode;

/// The properties players read.
const SHOWN: [&str; 5] = [
    "Text",
    "PlaceholderText",
    "ActionText",
    "ObjectText",
    "ToolTip",
];
const SHOWING: [&str; 6] = [
    "TextLabel",
    "TextButton",
    "TextBox",
    "ProximityPrompt",
    "Tool",
    "LocalizationTable",
];
/// The fields of a game's own tables that name something for people.
const NAMING: [&str; 10] = [
    "text",
    "title",
    "subtitle",
    "description",
    "desc",
    "displayname",
    "label",
    "header",
    "message",
    "tooltip",
];
/// What takes a text no player reads.
const UNREAD: [&str; 26] = [
    "print",
    "error",
    "assert",
    "warn",
    "require",
    "getservice",
    "waitforchild",
    "findfirst",
    "getattribute",
    "setattribute",
    "changedsignal",
    "tag",
    "match",
    "gsub",
    "find",
    "split",
    "brickcolor",
    "bindaction",
    "bindtorenderstep",
    "log",
    "debug",
    "track",
    "analytics",
    "getasync",
    "date",
    "isa",
];
/// Folders of code others wrote.
const OTHERS: [&str; 3] = ["/Packages/", "/_Index/", ".spec."];
/// The lines an answer prints.
const PRINTED: usize = 400;

/// A text by where it stands first, and in how many places it does.
struct Found {
    file: String,
    at: Value,
    text: String,
    more: usize,
}

/// Whether a text holds letters outside of `{names}` and tags.
fn has_words(text: &str) -> bool {
    let (mut depth, mut letters) = (0, 0);
    for letter in text.chars() {
        match letter {
            '{' | '<' => depth += 1,
            '}' | '>' => depth -= 1,
            _ if depth <= 0 && letter.is_alphabetic() => letters += 1,
            _ => {}
        }
    }
    letters > 1
}

/// Whether a text a script holds for no known use is written for people: more
/// than one word, in the letters of a sentence.
fn is_sentence(text: &str) -> bool {
    let words = text.split_whitespace().filter(|word| {
        let mut letters = word
            .trim_matches(|letter: char| !letter.is_alphanumeric())
            .chars();
        letters.next().is_some_and(char::is_alphabetic)
            && letters.all(|letter| letter.is_alphanumeric() || "'’-".contains(letter))
    });
    let begins = text.chars().find(|letter| letter.is_alphabetic());
    begins.is_some_and(char::is_uppercase)
        && has_words(text)
        && words.count() > 1
        && !text.contains("://")
        && !text.starts_with('{')
}

struct Shown {
    /// The bytes where the values of `SHOWN` and `NAMING` begin.
    wanted: Vec<usize>,
    /// The calls around that no player reads from.
    unread: usize,
    /// Everything before this byte was read with what holds it.
    read: usize,
    texts: Vec<(usize, String)>,
}

impl Shown {
    fn take(&mut self, value: &Expression) {
        let whole = bytes(value);
        self.read = whole.end;
        if self.unread > 0 {
            return;
        }
        let line = value.start_position().map_or(0, |at| at.line());
        let is_wanted = self.wanted.contains(&whole.start);
        let texts = sources(value).into_iter();
        let texts = texts.filter(|text| match is_wanted {
            true => has_words(text),
            false => is_sentence(text),
        });
        self.texts
            .extend(texts.map(|text| (line, with_formats(&text))));
    }

    fn want(&mut self, name: &str, value: &Expression) {
        if SHOWN.contains(&name) || NAMING.contains(&&*name.to_lowercase()) {
            self.wanted.push(bytes(value).start);
        }
    }
}

/// What a string says: its literal with the escapes read.
fn said(token: &TokenReference) -> String {
    let literal = match token.token().token_type() {
        TokenType::StringLiteral {
            literal,
            quote_type: StringLiteralQuoteType::Brackets,
            ..
        } => return literal.to_string(),
        TokenType::StringLiteral { literal, .. }
        | TokenType::InterpolatedString { literal, .. } => literal.as_str(),
        _ => return String::new(),
    };
    let mut text = String::new();
    let mut letters = literal.chars().peekable();
    while let Some(letter) = letters.next() {
        if letter != '\\' {
            text.push(letter);
            continue;
        }
        match letters.next() {
            Some('n') => text.push('\n'),
            Some('r') => text.push('\r'),
            Some('t') => text.push('\t'),
            Some('u') => {
                let code = letters.by_ref().skip(1).take_while(|letter| *letter != '}');
                let code = u32::from_str_radix(&code.collect::<String>(), 16).ok();
                text.extend(code.and_then(char::from_u32));
            }
            Some('z') => while letters.next_if(|next| next.is_whitespace()).is_some() {},
            Some(other) => text.push(other),
            None => {}
        }
    }
    text
}

/// The name a value goes by in an entry: the last one of `player.Coins.Value`
/// or `tostring(coins)` that says something.
fn parameter(value: &Expression, taken: &mut Vec<String>) -> String {
    let text = value.tokens().map(|token| token.token().to_string());
    let text = text.collect::<Vec<_>>().join(" ");
    let words = text.split(|letter: char| !letter.is_alphanumeric() && letter != '_');
    let words = words.filter(|word| word.starts_with(|letter: char| letter.is_alphabetic()));
    const SAYS_NOTHING: [&str; 7] = [
        "Value", "tostring", "math", "floor", "round", "self", "Name",
    ];
    const SIGNS: [&str; 9] = [
        "and", "or", "not", "if", "then", "else", "nil", "true", "false",
    ];
    let mut words = words
        .filter(|word| !SIGNS.contains(word))
        .collect::<Vec<_>>();
    if words.len() > 1 {
        let name = words.pop().unwrap_or_default();
        words.retain(|word| !SAYS_NOTHING.contains(word));
        if !SAYS_NOTHING.contains(&name) || words.is_empty() {
            words.push(name);
        }
    }
    let name = words.last().copied().unwrap_or("value").to_string();
    let same = taken.iter().filter(|known| **known == name).count();
    taken.push(name.clone());
    match same {
        0 => format!("{{{name}}}"),
        same => format!("{{{name}{}}}", same + 1),
    }
}

/// The texts an expression may give, each as the Source of an entry; none for
/// one that is no text.
fn sources(value: &Expression) -> Vec<String> {
    match value {
        Expression::String(token) => vec![said(token)],
        Expression::Parentheses { expression, .. }
        | Expression::TypeAssertion { expression, .. } => sources(expression),
        Expression::IfExpression(either) => {
            let others = either.else_if_expressions().into_iter().flatten();
            let others = others.map(ast::luau::ElseIfExpression::expression);
            let all = std::iter::once(either.if_expression()).chain(others);
            all.chain([either.else_expression()])
                .flat_map(sources)
                .collect()
        }
        Expression::BinaryOperator {
            binop: BinOp::And(_),
            rhs,
            ..
        } => sources(rhs),
        Expression::BinaryOperator {
            lhs,
            binop: BinOp::Or(_),
            rhs,
        } => [lhs, rhs]
            .into_iter()
            .flat_map(|side| sources(side))
            .collect(),
        Expression::BinaryOperator {
            binop: BinOp::TwoDots(_),
            ..
        }
        | Expression::InterpolatedString(_) => {
            let mut text = String::new();
            join(value, &mut text, &mut Vec::new());
            vec![text]
        }
        Expression::FunctionCall(call) => formatted(call).into_iter().collect(),
        _ => Vec::new(),
    }
}

static NUMBERS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{[^}]*\}|<[^>]*>|\d[\d.,:]*\d|\d").expect("a pattern"));
static FORMATS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(^|[^\d%])%[\d.]*[dsfi]\b").expect("a pattern"));

/// A text with `{1}`, `{2}` for what `%d` and `%s` in it stand for.
fn with_formats(text: &str) -> String {
    let mut count = 0;
    let text = FORMATS.replace_all(text, |found: &regex::Captures| {
        count += 1;
        format!("{}{{{count}}}", &found[1])
    });
    text.into_owned()
}

/// A text with `{1}`, `{2}` for its numbers; `None` where it has none.
fn with_numbers(text: &str) -> Option<String> {
    let mut count = 0;
    let open = NUMBERS.replace_all(text, |found: &regex::Captures| {
        if found[0].starts_with(['{', '<']) {
            return found[0].to_string();
        }
        count += 1;
        format!("{{{count}}}")
    });
    (count > 0).then(|| open.into_owned())
}

/// What `..` and backticks put together, in one text.
fn join(value: &Expression, text: &mut String, taken: &mut Vec<String>) {
    match value {
        Expression::BinaryOperator {
            lhs,
            binop: BinOp::TwoDots(_),
            rhs,
        } => {
            join(lhs, text, taken);
            join(rhs, text, taken);
        }
        Expression::String(token) => text.push_str(&said(token)),
        Expression::InterpolatedString(string) => {
            for segment in string.segments() {
                text.push_str(&said(&segment.literal));
                join(&segment.expression, text, taken);
            }
            text.push_str(&said(string.last_string()));
        }
        value => text.push_str(&parameter(value, taken)),
    }
}

/// The text of `string.format("%d coins", coins)` or `("%d coins"):format(coins)`.
fn formatted(call: &ast::FunctionCall) -> Option<String> {
    let suffixes = call.suffixes().collect::<Vec<_>>();
    let (pattern, arguments) = match (call.prefix(), &suffixes[..]) {
        (ast::Prefix::Expression(pattern), [ast::Suffix::Call(ast::Call::MethodCall(method))])
            if method.name().token().to_string() == "format" =>
        {
            (pattern.as_ref().clone(), arguments(method.args()))
        }
        (
            ast::Prefix::Name(string),
            [
                ast::Suffix::Index(ast::Index::Dot { name, .. }),
                ast::Suffix::Call(ast::Call::AnonymousCall(given)),
            ],
        ) if string.token().to_string() == "string" && name.token().to_string() == "format" => {
            let mut given = arguments(given).into_iter();
            (given.next()?.clone(), given.collect())
        }
        _ => return None,
    };
    let pattern = sources(&pattern).pop()?;
    let mut arguments = arguments.into_iter();
    let mut taken = Vec::new();
    let mut text = String::new();
    let mut letters = pattern.chars().peekable();
    while let Some(letter) = letters.next() {
        if letter != '%' || letters.next_if_eq(&'%').is_some() {
            text.push(letter);
            continue;
        }
        while letters
            .next_if(|next| !next.is_ascii_alphabetic())
            .is_some()
        {}
        letters.next();
        text.push_str(&match arguments.next() {
            Some(argument) => parameter(argument, &mut taken),
            None => "{value}".to_string(),
        });
    }
    Some(text)
}

fn arguments(given: &ast::FunctionArgs) -> Vec<&Expression> {
    match given {
        ast::FunctionArgs::Parentheses { arguments, .. } => arguments.iter().collect(),
        _ => Vec::new(),
    }
}

fn is_unread(callee: &TokenReference) -> bool {
    let callee = callee.token().to_string().to_lowercase();
    UNREAD.iter().any(|unread| callee.contains(unread)) || callee == "new"
}

/// Whether no player reads what `a.name(…)` takes.
fn calls_unread(call: &ast::FunctionCall) -> bool {
    let suffixes = call.suffixes().collect::<Vec<_>>();
    match (&suffixes[..], call.prefix()) {
        (
            [
                ..,
                ast::Suffix::Index(ast::Index::Dot { name, .. }),
                ast::Suffix::Call(ast::Call::AnonymousCall(_)),
            ],
            _,
        )
        | ([ast::Suffix::Call(ast::Call::AnonymousCall(_))], ast::Prefix::Name(name)) => {
            is_unread(name)
        }
        _ => false,
    }
}

impl Visitor for Shown {
    fn visit_assignment(&mut self, node: &ast::Assignment) {
        for (target, value) in node.variables().iter().zip(node.expressions()) {
            let target = target.to_string();
            self.want(target.trim().rsplit('.').next().unwrap_or_default(), value);
        }
    }

    fn visit_field(&mut self, node: &ast::Field) {
        if let ast::Field::NameKey { key, value, .. } = node {
            self.want(&key.token().to_string(), value);
        }
    }

    fn visit_function_call(&mut self, node: &ast::FunctionCall) {
        self.unread += usize::from(calls_unread(node));
    }

    fn visit_function_call_end(&mut self, node: &ast::FunctionCall) {
        self.unread -= usize::from(calls_unread(node));
    }

    fn visit_method_call(&mut self, node: &ast::MethodCall) {
        self.unread += usize::from(is_unread(node.name()));
    }

    fn visit_method_call_end(&mut self, node: &ast::MethodCall) {
        self.unread -= usize::from(is_unread(node.name()));
    }

    fn visit_expression(&mut self, value: &Expression) {
        let whole = bytes(value);
        if whole.start < self.read {
            return;
        }
        match value {
            Expression::BinaryOperator {
                binop: BinOp::TwoEqual(_) | BinOp::TildeEqual(_),
                ..
            } => self.read = whole.end,
            Expression::FunctionCall(call) if formatted(call).is_none() => {}
            Expression::Function(_) | Expression::TableConstructor(_) => {}
            value if !sources(value).is_empty() => self.take(value),
            _ => {}
        }
    }
}

/// The texts of a script with their lines; none where it does not parse.
fn texts_of(source: &str) -> Vec<(usize, String)> {
    if !source.contains(['"', '\'', '`', '['])
        || mlua::chunk::Compiler::new().compile(source).is_err()
    {
        return Vec::new();
    }
    let read = crate::studio::automation::on_luau_parser_stack(|| {
        let parsed = crate::studio::automation::parse_compiled_luau(source);
        let mut shown = Shown {
            wanted: Vec::new(),
            unread: 0,
            read: 0,
            texts: Vec::new(),
        };
        if parsed.errors().is_empty() {
            shown.visit_ast(parsed.ast());
        }
        shown.texts
    });
    read.unwrap_or_default()
}

/// The texts the instances of a store show, and the entries of its tables.
fn of_store(
    store: &Path,
    scope: &[String],
) -> Result<(Vec<Found>, Vec<localization::Entry>, usize)> {
    let (mut document, rows) = SettingsBytecode::read_by_rows(store)?;
    if let Some(mut rows) = rows {
        let mut read = vec![false; document.instances.len()];
        for row in 0..read.len() {
            if SHOWING.contains(&document.instances[row].class_name.as_str()) {
                let mut next = Some(row);
                while let Some(row) = next.filter(|row| !std::mem::replace(&mut read[*row], true)) {
                    next = document.instances[row].parent_index;
                }
            }
        }
        let read = read.iter().enumerate().filter(|(_, read)| **read);
        let read = read.map(|(row, _)| row).collect::<Vec<_>>();
        rows.fill(&mut document, &read)?;
    }
    let service = service_of_store(store).unwrap_or_default();
    let mut index = StoreIndex::new(&document);
    let (mut found, mut entries, mut untouched) = (Vec::new(), Vec::new(), 0);
    for (row, instance) in document.instances.iter().enumerate() {
        if instance.class_name == "LocalizationTable" {
            let contents = instance.properties.get("Contents");
            entries.extend(contents.and_then(localization::entries).unwrap_or_default());
            continue;
        }
        let typed = instance.class_name == "TextBox";
        let texts = SHOWN.iter().filter(|name| !typed || **name != "Text");
        let texts = texts.filter_map(|name| instance.properties.get(*name)?.as_str());
        for text in texts.filter(|text| has_words(text)) {
            let mut around =
                std::iter::successors(Some(row), |row| document.instances[*row].parent_index);
            if around.any(|row| {
                document.instances[row].properties.get("AutoLocalize") == Some(&json!(false))
            }) {
                untouched += 1;
                continue;
            }
            let mut above =
                std::iter::successors(Some(row), |row| document.instances[*row].parent_index);
            let top = above.clone().zip(above.by_ref().skip(1)).last();
            let top = top.map_or(service.clone(), |(top, _)| {
                format!("{service}.{}", document.instances[top].name)
            });
            let whole = format!("{service}.{}", index.path_text(&document, row, Some(0)));
            if !scope.is_empty() && !scope.iter().any(|scope| whole.contains(scope.as_str())) {
                continue;
            }
            found.push(Found {
                file: top,
                at: json!(instance.name),
                text: text.to_string(),
                more: 0,
            });
        }
    }
    Ok((found, entries, untouched))
}

pub(super) fn untranslated(
    root: &Path,
    source: &Path,
    args: &ScriptGrepArgs,
) -> Result<Value, Failure> {
    let mapping = ScriptMapping::new(root, source);
    let scope = args.scope.iter().chain(&args.paths);
    let scope = scope
        .flat_map(|scope| scope.split(','))
        .map(str::to_string)
        .collect::<Vec<_>>();
    let failed = |error: anyhow::Error| failure(format!("{error:#}"), "script-grep");
    let stores = stores_beside(source).map_err(failed)?;
    let stores = stores.par_iter().map(|store| of_store(store, &scope));
    let stores = stores.collect::<Result<Vec<_>>>().map_err(failed)?;
    let (mut found, mut entries, mut untouched) = (Vec::new(), Vec::new(), 0);
    for (texts, table, left) in stores {
        found.extend(texts);
        entries.extend(table);
        untouched += left;
    }
    let scopes = match Scopes::named(&mapping, &scope) {
        Err(_) if !found.is_empty() => None,
        scopes => Some(scopes?),
    };
    let scripts = linked(root, mapping.built()?);
    let scripts = scripts.par_iter().filter(|script| {
        scopes
            .as_ref()
            .is_some_and(|scopes| scopes.holds(&script.file))
            && !OTHERS.iter().any(|part| script.file.contains(part))
    });
    let texts = scripts.flat_map_iter(|script| {
        texts_of(&script.text)
            .into_iter()
            .map(|(line, text)| Found {
                file: script.file.clone(),
                at: json!(line),
                text,
                more: 0,
            })
    });
    found.extend(texts.collect::<Vec<_>>());
    let known = entries
        .iter()
        .map(|entry| localization::unnamed(localization::text(entry, "source")));
    let known = known.collect::<std::collections::HashSet<_>>();
    let open = found.iter().filter_map(|found| with_numbers(&found.text));
    let mut alike = HashMap::<String, usize>::new();
    open.for_each(|text| *alike.entry(text).or_default() += 1);
    let mut first = HashMap::<String, usize>::new();
    let mut lines = Vec::<Found>::new();
    let mut in_tables = 0;
    for mut found in found {
        let open = with_numbers(&found.text);
        let in_table = |text: &String| known.contains(&localization::unnamed(text));
        if in_table(&found.text) || open.as_ref().is_some_and(in_table) {
            in_tables += 1;
            continue;
        }
        if let Some(open) = open.filter(|open| alike[open] > 1) {
            found.text = open;
        }
        if let Some(at) = first.get(&found.text) {
            lines[*at].more += 1;
        } else {
            first.insert(found.text.clone(), lines.len());
            lines.push(found);
        }
    }
    let total = lines.len();
    lines.truncate(args.limit.unwrap_or(PRINTED));
    let mut notes = scopes.map_or_else(Vec::new, |scopes| scopes.unknown);
    notes.push(match total {
        0 => format!("every text found is in a table, {in_tables} in all"),
        _ => format!("in no LocalizationTable: {total}, in one: {in_tables}"),
    });
    if total > lines.len() {
        notes.push(format!(
            "{} printed: --in PLACE keeps to a part, -l {total} prints all",
            lines.len()
        ));
    }
    if untouched > 0 {
        notes.push(format!(
            "{untouched} left out: AutoLocalize is off there, so no table changes them"
        ));
    }
    notes.extend(localization::lacking(&entries));
    let mut results = Vec::<Value>::new();
    for found in lines {
        let hit = json!({
            "line": found.at,
            "text": localization::on_one_line(&found.text),
            "whole": true,
            "mark": (found.more > 0).then(|| format!("and {} more", found.more)),
        });
        match results
            .last_mut()
            .filter(|last| last["path"] == found.file.as_str())
        {
            Some(last) => last["hits"].as_array_mut().expect("hits").push(hit),
            None => results.push(json!({ "path": found.file, "hits": [hit] })),
        }
    }
    Ok(json!({ "results": results, "totalMatches": total, "note": notes.join("\n") }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_script_gives_the_texts_players_read_as_sources_of_entries() {
        for (source, expected) in [
            (r#"label.Text = "Shop""#, &["Shop"][..]),
            (r#"label.Text = "Buy\r\nnow""#, &["Buy\r\nnow"]),
            (r#"label.Name = "Shop""#, &[]),
            (r#"label.Text = "x" .. n"#, &[]),
            (
                r#"label.Text = "You have " .. tostring(coins) .. " coins""#,
                &["You have {coins} coins"],
            ),
            (
                "label.Text = `{player.Name} beat {other.Name}`",
                &["{player} beat {other}"],
            ),
            (
                r#"label.Text = string.format("%d/%.1f kills\n%d%%", kills, goal.Value, share)"#,
                &["{kills}/{goal} kills\n{share}%"],
            ),
            (r#"label.Text = ("%s wins"):format(name)"#, &["{name} wins"]),
            (
                r#"label.Text = if on then "On" elseif off then "Off" else open and "Open" or "Shut""#,
                &["On", "Off", "Open", "Shut"],
            ),
            (
                r#"notify(player, "Not enough coins")"#,
                &["Not enough coins"],
            ),
            (
                "label.Text = `Day {day}` -- every frame\n-- log it\nnotify(\"Not now, sorry\")",
                &["Day {day}", "Not now, sorry"],
            ),
            (r#"warn("Could not load data")"#, &[]),
            (
                r#"gui:WaitForChild("Shop Button"):Say("Not enough coins")"#,
                &["Not enough coins"],
            ),
            (r#"gui:WaitForChild("Shop Button").Visible = true"#, &[]),
            (r#"if mode == "Free For All" then end"#, &[]),
            (
                r#"return { Sword = { DisplayName = "Sword", Kind = "melee", Price = 5 } }"#,
                &["Sword"],
            ),
            (r#"label.Text = "Caf\u{E9} \"Noir\"""#, &["Café \"Noir\""]),
            (
                r#"return { Title = "Smash %d of %s: 25% done" }"#,
                &["Smash {1} of {2}: 25% done"],
            ),
            (
                r#"label.Text = "Level " .. (level or 5)"#,
                &["Level {level}"],
            ),
        ] {
            let texts = texts_of(source).into_iter().map(|(_, text)| text);
            assert_eq!(texts.collect::<Vec<_>>(), expected, "{source}");
        }
        let open = with_numbers("DAY 7: +1,500 {coins} <b size='3'>x2</b>");
        assert_eq!(
            open.as_deref(),
            Some("DAY {1}: +{2} {coins} <b size='3'>x{3}</b>")
        );
    }
}
