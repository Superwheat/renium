//! What a text search of the scripts looks for: the lines that hold its text,
//! and those that mean it without holding it, where a script uses the constant
//! or the remote it got by that text or builds a name that may be it.
use std::cell::OnceCell;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use rayon::prelude::*;
use regex::{Captures, Regex, RegexBuilder};

use super::luau_outline::{Part, luau_parts};
use super::tools::ScriptGrep;
use crate::app::mcp::checks::quoted;

/// Constants with more texts than this that hold the one searched for are not
/// followed to their uses: the search is for no one name.
const FOLLOWED_TEXTS: usize = 8;

/// A name built from pieces has at least this many letters and digits of the
/// name it may be.
const BUILT_FROM: usize = 3;

/// What follows a remote where it is fired or handled.
const REMOTE_USE: &str = r"[.:]\s*(?:U?Fire|Invoke|On(?:Server|Client)?(?:Event|Invoke)|Event\b)";

fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("a pattern of this file")
}

/// The query of a grep: literal text, or a regular expression when asked, for
/// whole words and for several texts, with or without regard to case.
pub(super) enum Query {
    Pattern(Regex),
    Folded(String),
    Literal(String),
}

impl Query {
    /// The query of a request, or why it is no regular expression where one was
    /// asked for, with a command that finds what it means.
    pub(super) fn new(request: &ScriptGrep) -> Result<Self, String> {
        match request.query.as_slice() {
            [] => Ok(Self::Literal(String::new())),
            [text] => Self::of(text, request.regex, request),
            texts => {
                let texts = texts.iter().map(|text| match request.regex {
                    true => text.clone(),
                    false => regex::escape(text),
                });
                Self::of(&texts.collect::<Vec<_>>().join("|"), true, request)
            }
        }
    }

    fn of(text: &str, is_pattern: bool, request: &ScriptGrep) -> Result<Self, String> {
        let text = match (is_pattern, request.word, request.case_insensitive) {
            (false, false, true) => return Ok(Self::Folded(text.to_ascii_lowercase())),
            (false, false, false) => return Ok(Self::Literal(text.to_owned())),
            (false, true, _) => regex::escape(text),
            (true, ..) => text.to_owned(),
        };
        let words = format!(r"\b{{start-half}}(?:{text})\b{{end-half}}");
        RegexBuilder::new(if request.word { &words } else { &text })
            .case_insensitive(request.case_insensitive)
            .build()
            .map(Self::Pattern)
            .map_err(|error| refusal(&text, &error.to_string()))
    }

    pub(super) fn matches(&self, line: &str) -> bool {
        match self {
            Self::Pattern(pattern) => pattern.is_match(line),
            Self::Folded(needle) => line.to_ascii_lowercase().contains(needle),
            Self::Literal(needle) => line.contains(needle),
        }
    }

    /// The parts of a line the query matches, in order.
    pub(super) fn parts<'a>(&self, line: &'a str) -> Vec<&'a str> {
        match self {
            Self::Pattern(pattern) => pattern
                .find_iter(line)
                .map(|found| found.as_str())
                .filter(|part| !part.is_empty())
                .collect(),
            Self::Folded(needle) => {
                let folded = line.to_ascii_lowercase();
                folded
                    .match_indices(needle.as_str())
                    .map(|(at, _)| &line[at..at + needle.len()])
                    .collect()
            }
            Self::Literal(needle) => line.matches(needle.as_str()).collect(),
        }
    }
}

/// Which lines a search shows where it does not show all: those with more of
/// several texts first, of these the ones that define what the text names and
/// that fire or handle a remote, then the others, the ones that only look
/// something up, and last of all comments.
pub(super) struct Ranking<'a> {
    query: &'a Query,
    texts: Vec<Query>,
}

impl<'a> Ranking<'a> {
    pub(super) fn new(query: &'a Query, request: &ScriptGrep) -> Self {
        let texts = request.query.iter();
        let texts = texts.filter_map(|text| Query::of(text, request.regex, request).ok());
        Self {
            query,
            texts: texts.collect(),
        }
    }

    /// Where a line has what is searched for.
    pub(super) fn at(&self, line: &str) -> usize {
        let part = self.query.parts(line).into_iter().next();
        part.map_or(0, |part| part.as_ptr() as usize - line.as_ptr() as usize)
    }

    /// The place of each of the lines `hits` of a script in that order.
    pub(super) fn of(&self, source: &str, hits: &[usize]) -> Vec<(bool, usize, u8)> {
        let comments = block_comments(source);
        let (mut lines, mut next) = (source.lines(), 1);
        let rank = |&hit: &usize| {
            let line = lines.nth(hit - next).unwrap_or_default();
            next = hit + 1;
            let mut comments = comments.iter();
            let code = line.split_once("--").map(|(code, _)| code);
            let comment = comments.any(|(first, last)| (*first..=*last).contains(&hit))
                || code.is_some_and(|code| !self.query.matches(code) && self.query.matches(line));
            let missing = self.texts.iter().filter(|text| !text.matches(line)).count();
            let missing = missing.min(self.texts.len().saturating_sub(1));
            (comment, missing, self.kind(line))
        };
        hits.iter().map(rank).collect()
    }

    fn kind(&self, line: &str) -> u8 {
        static DEFINED: LazyLock<Regex> = LazyLock::new(|| {
            pattern(
                r"^\s*(?:export\s+)?(?:(?:(?:local|const)\s+)?function\s+([\w.:]+)|(?:local|const|type)\s+(\w+)|([\w.]+)\s*=[^=])",
            )
        });
        static LOOKED_UP: LazyLock<Regex> = LazyLock::new(|| {
            pattern(r"=.*\b(?:require|GetService|WaitForChild|FindFirstChild)\s*\(")
        });
        static REMOTE: LazyLock<Regex> = LazyLock::new(|| pattern(REMOTE_USE));
        if REMOTE.is_match(line) {
            return 0;
        }
        if LOOKED_UP.is_match(line) {
            return 2;
        }
        let defined = DEFINED.captures(line);
        let name = defined.and_then(|found| found.iter().skip(1).flatten().next());
        u8::from(!name.is_some_and(|name| self.query.matches(name.as_str())))
    }
}

/// The first and last lines of the block comments of a script.
fn block_comments(source: &str) -> Vec<(usize, usize)> {
    static OPEN: LazyLock<Regex> = LazyLock::new(|| pattern(r"--\[(=*)\["));
    let lines = |from: usize, to: usize| source[from..to].matches('\n').count();
    let (mut found, mut at, mut line) = (Vec::new(), 0, 1);
    while let Some(open) = OPEN.captures_at(source, at) {
        let start = open.get(0).expect("the match").start();
        let close = format!("]{}]", &open[1]);
        let end = source[start..].find(&close);
        let end = end.map_or(source.len(), |end| start + end + close.len());
        let first = line + lines(at, start);
        line = first + lines(start, end);
        found.push((first, line));
        at = end;
    }
    found
}

/// Why `text` is no regular expression, and the command that finds what it
/// means where one does.
pub(super) fn refusal(text: &str, error: &str) -> String {
    let reason = error.rsplit("error: ").next().unwrap_or(error).trim();
    let instead = without_look_around(text).or_else(|| Some((escaped_code(text)?, None)));
    let instead = match instead {
        Some((text, None)) => format!("; use rbx sg -E {}", quoted(&text)),
        Some((text, Some(not))) => {
            format!("; use rbx sg -E {} --not {}", quoted(&text), quoted(&not))
        }
        None if reason.contains("look-around") => "; --not TEXT leaves lines out".to_owned(),
        None => String::new(),
    };
    format!(
        "{} is not a regular expression: {reason}{instead}",
        quoted(text)
    )
}

/// A pattern that holds code such as `Pop(main` with the alternatives that do
/// not parse as their text; `None` where that is not what is wrong with it,
/// as in one with an escape, which is meant as a pattern.
pub(super) fn escaped_code(text: &str) -> Option<String> {
    let error = Regex::new(text).err()?.to_string();
    if error.contains("not supported") {
        return None;
    }
    let parts = text.split('|').map(|part| match Regex::new(part) {
        Ok(_) => Some(part.to_owned()),
        Err(_) => (!part.contains('\\')).then(|| regex::escape(part)),
    });
    let escaped = parts.collect::<Option<Vec<_>>>()?.join("|");
    Regex::new(&escaped).is_ok().then_some(escaped)
}

/// A pattern of plain text as that text.
fn plain(pattern: &str) -> Option<String> {
    let (mut text, mut chars) = (String::new(), pattern.chars());
    while let Some(ch) = chars.next() {
        text.push(match ch {
            '\\' => chars.next().filter(|ch| !ch.is_alphanumeric())?,
            _ if regex::escape(ch.encode_utf8(&mut [0; 4])).len() == ch.len_utf8() => ch,
            _ => return None,
        });
    }
    Some(text)
}

/// A pattern without its look-around, which says the same with a character
/// class (`(?<![.\w])wait` as `(^|[^.\w])wait`), and the text to leave lines out
/// by where a class cannot say it.
fn without_look_around(text: &str) -> Option<(String, Option<String>)> {
    static LOOK: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"\(\?(<?)([=!])(\[(?:\\.|[^\]\\])*\]|(?:\\.|[^()\\])*)\)"));
    let (mut written, mut not, mut at) = (String::new(), None, 0);
    for found in LOOK.captures_iter(text) {
        let (whole, inside) = (found.get(0)?, &found[3]);
        let before = &text[..whole.start()];
        written.push_str(&before[at..]);
        at = whole.end();
        if &found[2] == "=" {
            written.push_str(&format!("(?:{inside})"));
            continue;
        }
        let one = inside.trim_start_matches('\\').chars().count() == 1;
        let set = inside
            .strip_prefix('[')
            .and_then(|set| set.strip_suffix(']'));
        let set = set.or(one.then_some(inside));
        let class = set.map(|set| match set.strip_prefix('^') {
            Some(set) => format!("[{set}]"),
            None => format!("[^{set}]"),
        });
        match (class, found[1].is_empty()) {
            (Some(class), false) => written.push_str(&format!("(^|{class})")),
            (Some(class), true) => written.push_str(&format!("({class}|$)")),
            (None, false) => not = Some(plain(&format!("{inside}{}", &text[at..]))?),
            (None, true) => not = Some(plain(&format!("{before}{inside}"))?),
        }
    }
    written.push_str(&text[at..]);
    (at > 0 && Regex::new(&written).is_ok()).then_some((written, not))
}

/// A name a line gives to the searched text or to the remote that goes by it.
struct Given<'a> {
    script: usize,
    line: usize,
    name: &'a str,
    local: bool,
    /// Only an indented line is in a function.
    indented: bool,
    /// The text; none for a remote, of which only the lines that fire or handle
    /// it are uses.
    text: Option<&'a str>,
}

/// The name a line gives to a text the query matches or to one that `is_built`
/// (`local BUY = "Shop:Buy"`), with that text, or to what goes by such a text
/// (`local buy = Remotes:WaitForChild("Buy")`, `remote.Name = "Buy"`).
fn given<'a>(
    line: &'a str,
    query: &Query,
    is_built: bool,
) -> Option<(bool, &'a str, Option<&'a str>)> {
    static GIVEN: LazyLock<Regex> = LazyLock::new(|| {
        pattern(r#"^\s*(local\s+|const\s+)?([\w.]+|\["[^"]+"\])\s*(?::[^=]*)?=\s*([^=\s].*)$"#)
    });
    static TEXT: LazyLock<Regex> =
        LazyLock::new(|| pattern(r#"^(?:"[^"]*"|'[^']*'|`[^`{]*`)\s*[,;]?\s*(?:--.*)?$"#));
    static NAMED: LazyLock<Regex> =
        LazyLock::new(|| pattern(r#"["']([^"']+)["']|\.(\w+)\s*(?:::.*)?[,;]?\s*$"#));
    let (before, after) = line.split_once('=')?;
    if query.matches(before) || !is_built && !query.matches(after) {
        return None;
    }
    let found = GIVEN.captures(line)?;
    let (local, name) = (found.get(1).is_some(), found.get(2)?.as_str());
    let value = found.get(3)?.as_str();
    if is_built || TEXT.is_match(value) && query.matches(value) {
        return Some(match name.strip_suffix(".Name") {
            Some(remote) => (local, remote, None),
            None => (local, name, Some(value)),
        });
    }
    let named = NAMED.captures_iter(value);
    let named = named.filter_map(|found| Some(found.get(1).or(found.get(2))?.as_str()));
    let is_class = |name: &str| name.ends_with("RemoteEvent") || name.ends_with("RemoteFunction");
    let named = named.filter(|name| !is_class(name)).last()?;
    query.matches(named).then_some((local, name, None))
}

/// Whether a line uses `name`: any that has it, or of a remote one that fires
/// or handles it.
fn uses_name(line: &str, name: &str, remote: bool) -> bool {
    static REMOTE: LazyLock<Regex> = LazyLock::new(|| pattern(&format!("^{REMOTE_USE}")));
    let in_word = |ch: char| ch.is_alphanumeric() || ch == '_';
    line.match_indices(name).any(|(at, _)| {
        let (before, after) = (&line[..at], &line[at + name.len()..]);
        !before.ends_with(|ch| in_word(ch) || matches!(ch, '.' | ':'))
            && match remote {
                true => REMOTE.is_match(after.trim_start()),
                false => name.ends_with(']') || !after.starts_with(in_word),
            }
    })
}

/// The word at the end of a name, without the quotes and brackets after it.
fn last_word(name: &str) -> &str {
    let name = name.trim_end_matches(|ch: char| ch.is_whitespace() || "\"')]".contains(ch));
    let word = name.rfind(|ch: char| !ch.is_alphanumeric() && ch != '_');
    word.map_or(name, |at| &name[at + 1..])
}

/// The last words of everything the scripts fire or handle.
fn fired(scripts: &[(String, String)]) -> HashSet<&str> {
    static REMOTE: LazyLock<Regex> = LazyLock::new(|| pattern(REMOTE_USE));
    let words = scripts.par_iter().flat_map_iter(|(_, source)| {
        let uses = REMOTE.find_iter(source);
        uses.map(|used| last_word(&source[..used.start()]))
    });
    words.collect()
}

/// The lines of the scripts that use a name the lines `found` in each give to
/// the searched text, as the script and the line. A local is used in the
/// function it is in, and a key of a table a module returns also by the scripts
/// that require the module.
pub(super) fn uses(
    scripts: &[(String, String)],
    found: &[Vec<usize>],
    built: &HashSet<(usize, usize)>,
    query: &Query,
) -> Vec<(usize, usize)> {
    let given_in = |script: usize| {
        let (mut lines, mut next) = (scripts[script].1.lines(), 1);
        let given = found[script].iter().filter_map(move |&line| {
            let line_text = lines.nth(line - next).unwrap_or_default();
            next = line + 1;
            let given = given(line_text, query, built.contains(&(script, line)));
            given.map(|(local, name, text)| Given {
                script,
                line,
                name,
                local,
                indented: line_text.starts_with(char::is_whitespace),
                text,
            })
        });
        given.collect::<Vec<_>>()
    };
    let all = (0..scripts.len()).into_par_iter().flat_map_iter(given_in);
    let mut all = all.collect::<Vec<_>>();
    let texts = all.iter().filter_map(|given| given.text);
    if texts.collect::<HashSet<_>>().len() > FOLLOWED_TEXTS {
        all.retain(|given| given.text.is_none());
    }
    if all.iter().any(|given| given.text.is_none()) {
        let fired = fired(scripts);
        all.retain(|given| given.text.is_some() || fired.contains(last_word(given.name)));
    }
    let by_script = all.chunk_by(|a, b| a.script == b.script);
    let by_script = by_script.collect::<Vec<_>>().into_par_iter();
    let uses = by_script.flat_map_iter(|given| uses_from(scripts, given));
    uses.collect()
}

/// The uses of the names one script gives.
fn uses_from(scripts: &[(String, String)], given: &[Given]) -> Vec<(usize, usize)> {
    let script = given[0].script;
    let (path, source) = &scripts[script];
    let (parts, required) = (OnceCell::new(), OnceCell::new());
    let parts = || {
        parts
            .get_or_init(|| luau_parts(source).unwrap_or_default())
            .as_slice()
    };
    let mut uses = Vec::new();
    let mut add = |given: &Given, at: usize, name: &str| {
        let remote = given.text.is_none();
        let from = if given.local { given.line } else { 0 };
        let lines = scripts[at].1.lines().enumerate().skip(from);
        let lines = lines.filter(|(_, line)| uses_name(line, name, remote));
        let lines = lines.map(|(index, line)| (index + 1, line));
        let lines = lines.filter(|(number, _)| (at, *number) != (script, given.line));
        let mut lines = lines.collect::<Vec<_>>();
        if given.local && given.indented && !lines.is_empty() {
            let around = parts().iter();
            let around =
                around.filter(|part| part.part <= Part::Callback && part.holds(given.line));
            if let Some(last) = around.map(|part| part.last_line).min() {
                lines.retain(|(number, _)| *number <= last);
            }
        }
        // A variable that is given something else later holds the text no more.
        let set = |(_, line): &(usize, &str)| {
            let after = line.trim_start().strip_prefix(name).map(str::trim_start);
            after.is_some_and(|after| after.starts_with('=') && !after.starts_with("=="))
        };
        if remote || !lines.iter().any(set) {
            uses.extend(lines.into_iter().map(|(number, _)| (at, number)));
        }
    };
    for given in given {
        if given.local {
            add(given, script, given.name);
            continue;
        }
        let key = parts().iter().rfind(|part| {
            let own = part.name.strip_suffix(given.name);
            part.part == Part::Key
                && part.first_line == given.line
                && own.is_some_and(|table| {
                    table.is_empty() || table.ends_with('.') || given.name.starts_with('[')
                })
        });
        let name = key.map_or(given.name, |part| &part.name);
        if given.text.is_none() || name.contains(['.', '[']) {
            add(given, script, name);
        }
        if key.is_none() {
            continue;
        }
        let (returned, modules) = required.get_or_init(|| requires_of(scripts, path, source));
        let below = returned.and_then(|table| name.strip_prefix(table));
        let below = match below.filter(|below| below.starts_with(['.', '['])) {
            Some(below) => below.to_owned(),
            None if name.starts_with('[') => name.to_owned(),
            None => format!(".{name}"),
        };
        for (at, module) in modules {
            add(given, *at, &format!("{module}{below}"));
        }
    }
    uses
}

/// The table the module at `path` returns, and the names other scripts give the
/// module, each with the script.
fn requires_of<'a>(
    scripts: &'a [(String, String)],
    path: &str,
    source: &'a str,
) -> (Option<&'a str>, Vec<(usize, &'a str)>) {
    static RETURNED: LazyLock<Regex> = LazyLock::new(|| {
        pattern(r"(?m)^return\s+(?:table\.freeze\s*\(\s*|setmetatable\s*\(\s*)?(\w+)")
    });
    let returned = RETURNED.captures_iter(source).last();
    let returned = returned.map(|found| found.get(1).expect("the table").as_str());
    let file = path.rsplit_once('.').map_or(path, |(file, _)| file);
    let file = file.strip_suffix("/init").unwrap_or(file);
    let module = file.rsplit('/').next().unwrap_or(file);
    let require = pattern(&format!(
        r#"(?m)^\s*(?:local|const)\s+(\w+)\s*(?::[^=\n]*)?=\s*require\b.*\b{}["'\])]*\s*\)"#,
        regex::escape(module)
    ));
    let others = scripts.iter().enumerate();
    let others = others.filter(|(_, (other, source))| other != path && source.contains(module));
    let named = others.flat_map(|(at, (_, source))| {
        let named = require.captures_iter(source);
        named.map(move |found| (at, found.get(1).expect("the name").as_str()))
    });
    (returned, named.collect())
}

/// The lines that build a name from pieces which may be one of `names`, and
/// whether each leaves a piece open: `` `SHOP:{kind}:Buy` ``, `"SHOP:" .. kind`
/// and `("SHOP:%s"):format(kind)` for `SHOP:Pets:Buy`. A piece that is a constant
/// of the script is read as its text.
pub(super) fn built(scripts: &[(String, String)], names: &[String]) -> Vec<((usize, usize), bool)> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\w[\w:./ -]*\w$"));
    let names = names.iter().filter(|name| NAME.is_match(name));
    let names = names.map(String::as_str).collect::<Vec<_>>();
    let ends = names.iter().filter_map(|name| {
        let head = name.char_indices().nth(2)?.0;
        let tail = name.char_indices().nth_back(1)?.0;
        let (head, tail) = (regex::escape(&name[..head]), regex::escape(&name[tail..]));
        Some(format!(r#"["'`]{head}|{tail}["'`]"#))
    });
    let ends = ends.collect::<Vec<_>>();
    if ends.is_empty() {
        return Vec::new();
    }
    // A line that may build one has a quoted text that starts or ends as it does.
    let ends = pattern(&ends.join("|"));
    let scripts = scripts.par_iter().enumerate();
    let built = scripts.flat_map_iter(|(script, (_, source))| {
        let (mut at, mut line, mut lines) = (0, 1, Vec::new());
        let constants = OnceCell::new();
        for found in ends.find_iter(source) {
            if found.start() < at {
                continue;
            }
            line += source[at..found.start()].matches('\n').count();
            let start = source[..found.start()].rfind('\n').map_or(0, |at| at + 1);
            let end = source[start..]
                .find('\n')
                .map_or(source.len(), |end| start + end);
            at = end;
            let open = builds_one(&source[start..end], &names, &|name| {
                let constants = constants.get_or_init(|| text_constants(source));
                constants.get(name).copied()
            });
            lines.extend(open.map(|open| ((script, line), open)));
        }
        lines
    });
    built.collect()
}

/// The names a script gives a text, with the text.
fn text_constants(source: &str) -> HashMap<&str, &str> {
    static CONSTANT: LazyLock<Regex> = LazyLock::new(|| {
        pattern(
            r#"(?m)^\s*(?:local|const)\s+(\w+)\s*(?::[^=\n]*)?=\s*["']([^"'\n]*)["']\s*(?:--.*)?$"#,
        )
    });
    let constants = CONSTANT.captures_iter(source).map(|found| found.extract());
    constants.map(|(_, [name, text])| (name, text)).collect()
}

/// Whether a text the line puts together may be one of `names`: with a piece
/// left open, or in full.
fn builds_one<'a>(
    line: &str,
    names: &[&str],
    constant: &dyn Fn(&str) -> Option<&'a str>,
) -> Option<bool> {
    const PIECE: &str =
        r#"(?:"[^"]*"|'[^']*'|`[^`]*`|\w+(?:[.:]\w+)*(?:\([^()"'`]*\)|\[[^\]"'`]*\])?)"#;
    static BUILT: LazyLock<Regex> =
        LazyLock::new(|| pattern(&format!(r"{PIECE}(?:\s*\.\.\s*{PIECE})*")));
    static PIECES: LazyLock<Regex> = LazyLock::new(|| pattern(PIECE));
    static OPEN: LazyLock<Regex> = LazyLock::new(|| pattern(r"\{([^{}]*)\}"));
    static FORMAT: LazyLock<Regex> = LazyLock::new(|| pattern(r"%[\d.]*[sdi]"));
    // An open piece is a NUL, which no name has.
    let piece = |name: &str| constant(name.trim()).unwrap_or("\0");
    BUILT.find_iter(line).find_map(|built| {
        let pieces = PIECES.find_iter(built.as_str()).map(|found| {
            let text = found.as_str();
            let inside = || &text[1..text.len() - 1];
            match text.chars().next() {
                Some('`') => OPEN
                    .replace_all(inside(), |found: &Captures| piece(&found[1]))
                    .into_owned(),
                Some('"' | '\'') => FORMAT.replace_all(inside(), "\0").into_owned(),
                _ => piece(text).to_owned(),
            }
        });
        let shape = pieces.collect::<String>();
        if !shape.contains('\0') {
            return names.contains(&shape.as_str()).then_some(false);
        }
        names
            .iter()
            .any(|name| may_be(&shape, name))
            .then_some(true)
    })
}

/// Whether a text with open pieces may be `name`. Where an open piece begins or
/// ends inside a word of the name (`{x}ing` in `String`), it is not.
fn may_be(shape: &str, name: &str) -> bool {
    let mut fixed = shape.split('\0');
    let (first, last) = (fixed.next().unwrap_or(""), fixed.next_back().unwrap_or(""));
    let rest = name.strip_prefix(first);
    let Some(mut rest) = rest.and_then(|rest| rest.strip_suffix(last)) else {
        return false;
    };
    let inside_word = |before: &str, after: &str| {
        let before = before.chars().next_back();
        before.is_some_and(char::is_alphabetic) && after.starts_with(char::is_lowercase)
    };
    if rest.is_empty() || inside_word(first, rest) || inside_word(rest, last) {
        return false;
    }
    for fixed in fixed.filter(|fixed| !fixed.is_empty()) {
        match rest.find(fixed).filter(|at| *at > 0) {
            Some(at) => rest = &rest[at + fixed.len()..],
            None => return false,
        }
    }
    let told = shape.chars().filter(|ch| ch.is_alphanumeric()).count();
    !rest.is_empty() && told >= BUILT_FROM
}
