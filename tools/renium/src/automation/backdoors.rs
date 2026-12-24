//! `rbx sg --backdoors`: what free models use to bring in, hide and send out
//! more than they show.
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;
use std::sync::LazyLock;

use rayon::prelude::*;
use regex::Regex;
use serde_json::{Value, json};

use super::Failure;
use super::luau_names::names;
use super::tools::{Scopes, ScriptMapping, copies_mark};
use crate::cli::ScriptGrepArgs;

/// Names that run or fetch code, which few games write to hide them.
const REACHING: [&str; 4] = ["require", "loadstring", "getfenv", "setfenv"];

fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("a pattern of this file")
}

/// The text that `\114\101` or `\x72\x65` spell.
fn spelled(codes: &str) -> String {
    let codes = codes
        .split('\\')
        .filter_map(|code| match code.strip_prefix('x') {
            Some(code) => u8::from_str_radix(code, 16).ok(),
            None => code.parse().ok(),
        });
    codes
        .map(char::from)
        .filter(|letter| !letter.is_control())
        .collect()
}

/// What a line does that few games do, as the byte it begins at and the words
/// for it.
fn of_line(line: &str) -> Vec<(usize, String)> {
    static GAP: LazyLock<Regex> = LazyLock::new(|| pattern(r"\S\s{60,}([^\s-]|-[^-])"));
    static CODES: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"(?:\\\d{1,3}){5,}|(?:\\x[0-9a-fA-F]{2}){5,}"));
    static CHARS: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"string\.char\(\s*\d+(?:\s*,\s*\d+){3,}"));
    static WORD: LazyLock<Regex> = LazyLock::new(|| pattern(r#"["'](\w+)["']"#));
    static SENT: LazyLock<Regex> = LazyLock::new(|| {
        pattern(r"[:.](?:PostAsync|RequestAsync|GetAsync)\(.*?https?://([\w.-]+)")
    });
    static ASSET: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"[:.](?:LoadAsset\w*|GetObjects)\((.{0,40})"));
    static BOUGHT: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"[:.]Prompt\w*Purchase\w*\([^,()]+,\s*(\d{5,})"));
    static AWAY: LazyLock<Regex> = LazyLock::new(|| pattern(r"[:.]Teleport\w*\(\s*(\d{5,})"));
    let mut found = Vec::new();
    let mut tell = |known: &Regex, words: &dyn Fn(&regex::Captures) -> Option<String>| {
        for one in known.captures_iter(line) {
            if let Some(words) = words(&one) {
                let at = one.get(1).or(one.get(0)).map_or(0, |part| part.start());
                found.push((at, words));
            }
        }
    };
    tell(&GAP, &|_| Some("code pushed out of sight".into()));
    tell(&CODES, &|found| {
        let text = spelled(&found[0]);
        let is_word = text.len() > 3 && text.chars().all(|letter| letter.is_ascii_graphic());
        is_word.then(|| format!("codes for \"{text}\""))
    });
    tell(&CHARS, &|_| Some("text made of codes".into()));
    if line.contains("reverse") {
        tell(&WORD, &|found| {
            let text = found[1].chars().rev().collect::<String>();
            REACHING
                .contains(&&*text)
                .then(|| format!("\"{text}\" backwards"))
        });
    }
    tell(&SENT, &|found| Some(format!("talks to {}", &found[1])));
    tell(&ASSET, &|_| Some("inserts an asset".into()));
    tell(&BOUGHT, &|found| {
        Some(format!("offers {} for sale", &found[1]))
    });
    tell(&AWAY, &|found| {
        Some(format!("takes players to place {}", &found[1]))
    });
    let comment = line.find("--").unwrap_or(line.len());
    found.retain(|(at, _)| *at < comment);
    found
}

/// The marks of a script's lines.
fn marks(text: &str) -> BTreeMap<usize, Vec<(usize, String)>> {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| pattern(r"^(?:0x[0-9a-fA-F]+|\d+)$"));
    static COMPUTED: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"tonumber|\.Value\b|GetAttribute|\.\.\s*[\x22']|[\x22']\s*\.\."));
    let mut marks = BTreeMap::<usize, Vec<_>>::new();
    for (index, line) in text.lines().enumerate() {
        let found = of_line(line);
        if !found.is_empty() {
            marks.insert(index + 1, found);
        }
    }
    let read = names(text).unwrap_or_default();
    for (at, used) in read.uses.iter().enumerate() {
        if used.definition.is_some() || !REACHING.contains(&&*used.name) {
            continue;
        }
        let words = match used.name.as_str() {
            "loadstring" => "runs text as code".to_string(),
            "getfenv" | "setfenv" => "reaches functions by a text".to_string(),
            _ => {
                let start = |given: &Range<usize>| given.start == used.start;
                let given = read.calls.iter().find_map(|call| {
                    if call.root == Some(at) && text[call.callee.clone()].trim_end() == "require" {
                        return Some(call.arguments.first());
                    }
                    let is_protected = text[call.callee.clone()].ends_with("pcall");
                    let given = is_protected && call.arguments.first().is_some_and(start);
                    given.then(|| call.arguments.last())
                });
                let given = match given {
                    Some(Some(given)) => given,
                    Some(None) => continue,
                    None => {
                        let words = "require under another name".to_string();
                        marks.entry(used.line).or_default().push((0, words));
                        continue;
                    }
                };
                let named = read.uses.iter().find(|used| used.start == given.start);
                let known = named.and_then(|named| {
                    let known = &read.definitions[named.definition?];
                    (text[given.clone()] == known.name).then_some(known.value.clone()?)
                });
                let given = text[known.unwrap_or(given.clone())].trim();
                if NUMBER.is_match(given) {
                    format!("runs asset {given} of the Creator Store")
                } else if COMPUTED.is_match(given) {
                    "runs what a value names".to_string()
                } else {
                    continue;
                }
            }
        };
        let start = text[..used.start].rfind('\n').map_or(0, |end| end + 1);
        let marks = marks.entry(used.line).or_default();
        marks.push((used.start - start, words));
    }
    marks
}

pub(super) fn backdoors(
    root: &Path,
    source: &Path,
    args: &ScriptGrepArgs,
) -> Result<Value, Failure> {
    let mapping = ScriptMapping::new(root, source);
    let scope = args.scope.iter().chain(&args.paths).cloned();
    let scope = Scopes::named(&mapping, &scope.collect::<Vec<_>>())?;
    let mut by_text = BTreeMap::<String, Vec<String>>::new();
    let scripts = mapping.texts(|path| scope.holds(path))?;
    let count = scripts.len();
    for (path, text) in scripts {
        by_text.entry(text).or_default().push(path);
    }
    let found = by_text.par_iter().filter_map(|(text, paths)| {
        let marks = marks(text);
        let lines = text.lines().collect::<Vec<_>>();
        let hits = marks.into_iter().map(|(line, mut marks)| {
            marks.sort();
            let at = marks.last().map_or(0, |(at, _)| *at);
            let mut words = marks
                .into_iter()
                .map(|(_, words)| words)
                .collect::<Vec<_>>();
            words.dedup();
            json!({ "line": line, "text": lines[line - 1], "at": at, "mark": words.join(", ") })
        });
        let hits = hits.collect::<Vec<_>>();
        let copies = paths[1..].iter().map(String::as_str).collect::<Vec<_>>();
        let mut result = json!({ "path": paths[0], "hits": hits });
        if let Some(mark) = copies_mark(&paths[0], &copies) {
            result["mark"] = json!(mark);
            result["copies"] = json!(copies);
        }
        (!hits.is_empty()).then_some((paths[0].clone(), result))
    });
    let found = found.collect::<BTreeMap<_, _>>();
    let mut notes = scope.unknown;
    if found.is_empty() {
        notes.push(format!(
            "none of {count} scripts loads code by an id or a text, hides some, sends data out, sells by a fixed id or takes players away"
        ));
    }
    let mut result = json!({ "results": found.into_values().collect::<Vec<_>>() });
    if !notes.is_empty() {
        result["note"] = json!(notes.join("\n"));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::marks;

    #[test]
    fn code_that_free_models_hide_is_named() {
        let gap = " ".repeat(300);
        for (source, told) in [
            (
                "require(4867299721).load()",
                "runs asset 4867299721 of the Creator Store",
            ),
            (
                "local id = 0x1F\nrequire(id)",
                "runs asset 0x1F of the Creator Store",
            ),
            ("require(script.Id.Value)", "runs what a value names"),
            (
                "require(tonumber(\"12\" .. \"34\"))",
                "runs what a value names",
            ),
            ("local r = require\nr(12345)", "require under another name"),
            (
                "pcall(require, script.Shop) pcall(require, 12345)",
                "runs asset 12345 of the Creator Store",
            ),
            (
                "local Shop = require(script.Shop)\nlocal function require() end",
                "",
            ),
            ("local ls = loadstring -- run", "runs text as code"),
            (
                "getfenv()[string.reverse(\"eriuqer\")](1)",
                "reaches functions by a text, \"require\" backwards",
            ),
            (
                "local s = \"\\114\\101\\113\\117\\105\\114\\101\"",
                "codes for \"require\"",
            ),
            (
                &format!("print(1){gap}print(2)"),
                "code pushed out of sight",
            ),
            (&format!("print(1){gap}-- print(2)"), ""),
            (
                "Http:PostAsync(\"https://discord.com/api/webhooks/1\", body)",
                "talks to discord.com",
            ),
            ("-- Http:PostAsync(\"https://discord.com/\")", ""),
            (
                "Market:PromptProductPurchase(player, 918273645)",
                "offers 918273645 for sale",
            ),
            ("Market:PromptProductPurchase(player, Products.Coins)", ""),
            (
                "Teleport:Teleport(606849621, p)",
                "takes players to place 606849621",
            ),
        ] {
            let found = marks(source).into_values().map(|mut marks| {
                marks.sort();
                let words = marks.into_iter().map(|(_, words)| words);
                words.collect::<Vec<_>>().join(", ")
            });
            assert_eq!(found.collect::<Vec<_>>().join("; "), told, "{source}");
        }
    }
}
