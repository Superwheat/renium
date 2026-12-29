//! Checks kept by name. `RENIUM/checks/NAME.txt` holds the steps of a batch
//! that worked as command lines, each followed by what it answered.
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::Result;
use regex::Regex;
use serde_json::Value;
use similar::{Algorithm, DiffOp, DiffTag};

use super::step_subcommand;
use crate::daemon::shortage;
use crate::project::config::try_resolve_project_path;
use crate::project::experience::find_experience_root;
use crate::system::captures::is_image_file_name;
use crate::system::files::canonical_path;

/// Stands in a kept answer for a part that differs between two runs of the
/// same game, such as a time, an id or a position.
const VARIES: &str = "<varies>";
const FOLDER: &str = "RENIUM/checks";
const LONGEST_ANSWER: usize = 20_000;

pub(super) type Values = Vec<(String, String)>;

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Line {
    pub(super) args: Vec<String>,
    pub(super) stdin: Option<String>,
    pub(super) answer: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Check {
    pub(super) name: String,
    pub(super) proves: String,
    pub(super) values: Values,
    /// The alias and the place id, for the day the alias is another one.
    pub(super) place: String,
    pub(super) folder: String,
    /// The errors that came with the kept answers, by `error_key`.
    pub(super) errors: Vec<String>,
    pub(super) steps: Vec<Line>,
}

/// The project folder that keeps the checks for `cwd`: the experience, whose
/// places share them, or the project.
pub(super) fn root(cwd: &Path) -> Option<PathBuf> {
    let project = try_resolve_project_path(None, Some(cwd)).ok().flatten();
    let folder = match find_experience_root(cwd) {
        Ok(Some(experience)) => experience,
        _ => project?.parent()?.to_path_buf(),
    };
    canonical_path(&folder).ok()
}

/// The next word of a command line, read as a shell reads it, and what
/// follows; no word at the end of the line.
pub(super) fn next_word(text: &str) -> Result<(Option<String>, &str), String> {
    let mut word = None::<String>;
    let mut quote = None;
    let mut chars = text.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        match (quote, ch) {
            (None, '\n') => return Ok((word, &text[at..])),
            (None, ' ' | '\t') if word.is_some() => return Ok((word, &text[at..])),
            (None, ' ' | '\t') => {}
            (None, '$') if text[at..].starts_with("$'") => {
                quote = Some(ch);
                chars.next();
                word.get_or_insert_default();
            }
            (Some('$'), '\'') => quote = None,
            (Some('$'), '\\') => {
                let word = word.get_or_insert_default();
                match chars.next() {
                    Some((_, 'n')) => word.push('\n'),
                    Some((_, 't')) => word.push('\t'),
                    Some((_, 'r')) => word.push('\r'),
                    Some((_, next @ ('\\' | '\'' | '"'))) => word.push(next),
                    next => word.extend([ch].into_iter().chain(next.map(|(_, next)| next))),
                }
            }
            (None, '\'' | '"') => {
                quote = Some(ch);
                word.get_or_insert_default();
            }
            (Some(open), _) if ch == open && open != '$' => quote = None,
            (None | Some('"'), '\\') => {
                let escaped = chars.next_if(|(_, next)| {
                    matches!(next, '"' | '\\')
                        || quote.is_none() && matches!(next, '\'' | ' ' | '\n')
                        || quote.is_some() && matches!(next, '$' | '`')
                });
                match escaped {
                    Some((_, '\n')) => {}
                    escaped => word
                        .get_or_insert_default()
                        .push(escaped.map_or(ch, |(_, next)| next)),
                }
            }
            _ => word.get_or_insert_default().push(ch),
        }
    }
    match quote {
        Some(open) => Err(format!("a {open} is never closed")),
        None => Ok((word, "")),
    }
}

pub(crate) fn quoted(word: &str) -> String {
    static PLAIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\w@%+=:,./{}-]+$").unwrap());
    if PLAIN.is_match(word) {
        word.to_owned()
    } else if word.contains('\'') {
        format!("\"{}\"", word.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        format!("'{word}'")
    }
}

fn value_word((name, value): &(String, String)) -> String {
    format!("{name}={}", quoted(value))
}

fn given_value(word: &str) -> Option<(String, String)> {
    let (name, value) = word.split_once('=')?;
    let named = !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_');
    named.then(|| (name.to_owned(), value.to_owned()))
}

/// `NAME item=Dog price=50: what it proves`, the text of `keep`.
pub(super) fn read_keep(text: &str) -> Result<Check, String> {
    let mut check = Check::default();
    let mut rest = text.trim();
    while let Ok((Some(word), after)) = next_word(rest) {
        let bare = word.strip_suffix(':').unwrap_or(&word);
        if check.name.is_empty() {
            check.name = kept_name(bare)?;
        } else if let Some(value) = given_value(bare) {
            check.values.push(value);
        } else {
            break;
        }
        rest = after;
        if bare != word {
            break;
        }
    }
    if check.name.is_empty() {
        return Err("keep takes a name, such as \"shop: buying takes the price\"".into());
    }
    check.proves = rest.split_whitespace().collect::<Vec<_>>().join(" ");
    Ok(check)
}

fn kept_name(name: &str) -> Result<String, String> {
    let fits = name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    if !fits {
        return Err(format!(
            "{name:?} cannot name a check: use letters, digits and -, a letter first"
        ));
    }
    Ok(name.to_ascii_lowercase())
}

/// `do`'s words: names, each followed by the values it takes.
pub(super) fn read_names(words: &[String]) -> Result<Vec<(String, Values)>, String> {
    let mut asked: Vec<(String, Values)> = Vec::new();
    for given in words {
        let mut words = vec![given.clone()];
        if given_value(given).is_none() {
            words.clear();
            let mut rest = given.as_str();
            while let (Some(word), after) = next_word(rest)? {
                words.push(word);
                rest = after;
            }
        }
        for word in words {
            match (given_value(&word), asked.last_mut()) {
                (Some(value), Some((_, values))) => values.push(value),
                (Some(_), None) => return Err(format!("Name a check before {word}")),
                (None, _) => asked.push((kept_name(&word)?, Vec::new())),
            }
        }
    }
    Ok(asked)
}

pub(super) fn filled(text: &str, values: &Values) -> String {
    values.iter().fold(text.to_owned(), |text, (name, value)| {
        text.replace(&format!("{{{name}}}"), value)
    })
}

impl Line {
    pub(super) fn filled(&self, values: &Values) -> Self {
        Self {
            args: self.args.iter().map(|arg| filled(arg, values)).collect(),
            stdin: self.stdin.as_deref().map(|text| filled(text, values)),
            answer: self.answer.clone(),
        }
    }

    pub(super) fn shown(&self) -> String {
        shown(&self.args)
    }
}

pub(super) fn shown(args: &[String]) -> String {
    let args = crate::app::report::without_secrets(args.iter().cloned());
    let words = args.iter().map(|word| quoted(word));
    cut(&words.collect::<Vec<_>>().join(" "), 90)
}

pub(super) fn cut(text: &str, longest: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(longest) {
        Some((end, _)) => format!("{}...", &text[..end]),
        None => text,
    }
}

/// The steps in `text`, one command to a line.
pub(super) fn read_steps(text: &str) -> Result<Check, String> {
    let text = text.replace("\r\n", "\n");
    let mut check = Check::default();
    let mut rest = text.as_str();
    while !rest.is_empty() {
        rest = rest.trim_start();
        let line = rest.split('\n').next().unwrap_or_default();
        if let Some(note) = line.strip_prefix('#') {
            let (key, value) = note.split_once(':').unwrap_or_default();
            let value = value.trim();
            match key.trim() {
                "proves" => check.proves = value.to_owned(),
                "place" => check.place = value.to_owned(),
                "folder" => check.folder = value.to_owned(),
                "error" => check.errors.push(value.to_owned()),
                "values" => {
                    let mut left = value;
                    while let (Some(word), after) = next_word(left)? {
                        check.values.extend(given_value(&word));
                        left = after;
                    }
                }
                _ => {}
            }
            rest = &rest[line.len()..];
        } else if let Some(answer) = line.strip_prefix('|') {
            let step = check.steps.last_mut().ok_or("an answer has no step")?;
            let answer = answer.strip_prefix(' ').unwrap_or(answer);
            step.answer = Some(match step.answer.take() {
                Some(earlier) => format!("{earlier}\n{answer}"),
                None => answer.to_owned(),
            });
            rest = &rest[line.len()..];
        } else if let Some(input) = rest.strip_prefix('<') {
            let step = check.steps.last_mut().ok_or("an input has no step")?;
            (step.stdin, rest) = next_word(input)?;
        } else {
            let mut args = Vec::new();
            let mut left = rest.strip_prefix('>').unwrap_or(rest);
            while let (Some(word), after) = next_word(left)? {
                args.push(word);
                left = after;
            }
            if args.first().is_some_and(|word| word == "rbx") {
                args.remove(0);
            }
            if !args.is_empty() {
                check.steps.push(Line {
                    args,
                    ..Line::default()
                });
            }
            rest = left;
        }
    }
    for step in &mut check.steps {
        if let Some(answer) = &mut step.answer {
            *answer = in_todays_words(&step.args, answer);
        }
    }
    Ok(check)
}

impl Check {
    pub(super) fn call(&self) -> String {
        let values = self.values.iter().map(value_word);
        std::iter::once(self.name.clone())
            .chain(values)
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub(super) fn text(&self) -> String {
        let mut out = format!("# Run it with: rbx do {}\n", self.call());
        let values = self.values.iter().map(value_word).collect::<Vec<_>>();
        for (key, value) in [
            ("proves", &self.proves),
            ("values", &values.join(" ")),
            ("place", &self.place),
            ("folder", &self.folder),
        ] {
            if !value.is_empty() {
                out.push_str(&format!("# {key}: {value}\n"));
            }
        }
        for error in &self.errors {
            out.push_str(&format!("# error: {error}\n"));
        }
        for step in &self.steps {
            let words = step.args.iter().map(|word| quoted(word));
            out.push_str(&format!("\n> {}\n", words.collect::<Vec<_>>().join(" ")));
            if let Some(input) = &step.stdin {
                let input = input.replace("\r\n", "\n");
                out.push_str(&format!("< {}\n", quoted(&input)));
            }
            for line in step.answer.iter().flat_map(|answer| answer.split('\n')) {
                out.push_str(format!("| {line}").trim_end());
                out.push('\n');
            }
        }
        out
    }

    pub(super) fn save(&self, root: &Path) -> Result<()> {
        let path = root.join(FOLDER).join(format!("{}.txt", self.name));
        crate::system::files::write_utf8_file(&path, &self.text())?;
        crate::project::workflows::refresh_project_map(root)
    }
}

/// The checks kept in `root`, by name.
fn all(root: &Path) -> Vec<Check> {
    let mut checks = std::fs::read_dir(root.join(FOLDER))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = path.file_stem()?.to_str()?.to_owned();
            let kept = path.extension()? == "txt" && kept_name(&name).ok()? == name;
            let text = kept.then(|| std::fs::read_to_string(&path).ok())??;
            Some(Check {
                name,
                ..read_steps(&text).ok()?
            })
        })
        .collect::<Vec<_>>();
    checks.sort_by(|a, b| a.name.cmp(&b.name));
    checks
}

/// One line for each kept check: how to run it and what it proves.
pub(crate) fn listing(root: &Path) -> Vec<String> {
    all(root)
        .iter()
        .map(|check| {
            let proves = if check.proves.is_empty() {
                let steps = check.steps.iter().filter(|step| step.args[0] != "play");
                cut(&steps.map(Line::shown).collect::<Vec<_>>().join("; "), 120)
            } else {
                cut(&check.proves, 160)
            };
            format!("`rbx do {}`: {proves}", check.call())
        })
        .collect()
}

pub(super) fn find(root: Option<&Path>, name: &str) -> Result<Check, String> {
    let kept = root.map(all).unwrap_or_default();
    if let Some(check) = kept.iter().find(|check| check.name == name) {
        return Ok(check.clone());
    }
    let unread = root.map(|root| root.join(FOLDER).join(format!("{name}.txt")));
    if let Some(text) = unread.and_then(|path| std::fs::read_to_string(path).ok())
        && let Err(error) = read_steps(&text)
    {
        return Err(format!("{FOLDER}/{name}.txt cannot be read: {error}"));
    }
    let Some(root) = root.filter(|_| !kept.is_empty()) else {
        return Err(format!(
            "No check is kept here yet. A call that worked with \"keep\":\"{name}\" next to its steps keeps them"
        ));
    };
    Err(format!(
        "No check is named {name}. Kept here:\n{}",
        listing(root).join("\n")
    ))
}

/// The errors an answer tells, each with its stack, and the lines around them.
fn split_errors(text: &str) -> (Vec<String>, Vec<&str>) {
    let (mut errors, mut rest) = (Vec::<String>::new(), Vec::new());
    let mut inside = false;
    for line in text.lines().map(str::trim_end) {
        inside = line.starts_with("[error] ") || inside && line.starts_with("  ");
        if !inside {
            rest.push(line);
        } else if let Some(error) = errors.last_mut().filter(|_| line.starts_with("  ")) {
            error.push('\n');
            error.push_str(line);
        } else {
            errors.push(line.to_owned());
        }
    }
    (errors, rest)
}

pub(super) fn errors(text: &str) -> Vec<String> {
    split_errors(text).0
}

/// What an error is known by from run to run: its message without the side it
/// came from, how often it came and the ids in it. Nothing for one that is only
/// told again.
pub(super) fn error_key(error: &str) -> Option<String> {
    static KEY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^\[error\] (?:(?:server|client)([^:]*): )?(.*?)(?: \(x\d+\))?(?: \(\+\d+ .*\))?$",
        )
        .unwrap()
    });
    static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d{6,}").unwrap());
    let key = KEY.captures(error.lines().next()?)?;
    let again = key
        .get(1)
        .is_some_and(|from| from.as_str().ends_with(", again"));
    (!again).then(|| ID.replace_all(key[2].trim(), "0").into_owned())
}

/// What an answer says about the game, without its errors and without the
/// times, paths and session ids Renium adds to it.
pub(super) fn facts(args: &[String], text: &str) -> String {
    let command = step_subcommand(args).map_or("", |(_, command)| command);
    let (_, rest) = split_errors(text);
    let label = |line: &str| line.ends_with(" console:") || line == "while the game closed:";
    let lines = rest.iter().enumerate().filter(|(index, line)| {
        let empty = || rest.get(index + 1).is_none_or(|next| label(next));
        let own = [
            "hint:",
            "[renium]",
            "[player]",
            "[ended]",
            SOUND,
            shortage::MARK,
        ];
        let same = [" console: empty", " console: the same as the server's"];
        let left_out = own.iter().any(|own| line.starts_with(own))
            || same.iter().any(|same| line.ends_with(same))
            || label(line) && empty();
        !left_out
    });
    let lines = lines.map(|(_, line)| *line);
    let text = lines.collect::<Vec<_>>().join("\n");
    let mut values = serde_json::Deserializer::from_str(&text).into_iter::<Value>();
    let read = match command {
        "l" | "lc" | "exec-luau" | "exec-client-luau" => None,
        _ => values.next().and_then(Result::ok),
    };
    let told = match read {
        Some(Value::Object(mut answer)) => {
            let mut rest = text[values.byte_offset()..].trim();
            match command {
                "play" | "test" => answer.retain(|key, _| {
                    matches!(
                        key.as_str(),
                        "until"
                            | "clientUntil"
                            | "untilConsole"
                            | "result"
                            | "clientResult"
                            | "readAt"
                            | "screen"
                            | "fixture"
                            | "consoleErrors"
                    )
                }),
                "sc" | "shot" | "screenshot" | "rs" | "record-start" | "re" | "record-end" => {
                    answer.retain(|key, _| matches!(key.as_str(), "same" | "differs"));
                    rest = "";
                }
                _ => {
                    answer.retain(|key, value| !passing(key, value));
                    if ACTS.contains(&command) {
                        retire(&mut answer);
                    }
                    let items = answer.get_mut("items").and_then(Value::as_array_mut);
                    if command == "ui" {
                        for item in items.into_iter().flatten().filter_map(Value::as_object_mut) {
                            item.remove("id");
                        }
                    }
                }
            }
            let said = if answer.is_empty() {
                String::new()
            } else {
                Value::Object(answer).to_string()
            };
            [said.as_str(), rest]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        }
        _ => without_notes(&text).to_owned(),
    };
    match told.char_indices().nth(LONGEST_ANSWER) {
        Some((end, _)) => format!(
            "{}\n(all of it: {})",
            &told[..end],
            crate::system::files::sha256_hex(told.as_bytes())
        ),
        None => told,
    }
}

/// Begins what Renium says is wrong with a sound. Which one plays is often up
/// to chance, and it is told only once in a while.
const SOUND: &str = "[sound] ";

/// What an answer says is wrong with sounds, or with the computer's memory.
pub(super) fn sounds(text: &str) -> impl Iterator<Item = String> {
    let told = |line: &&str| {
        [SOUND, shortage::MARK]
            .iter()
            .any(|mark| line.starts_with(mark))
    };
    let lines = text.lines().filter(told);
    lines.map(|line| line.trim_end().to_owned())
}

/// A text without the lines Renium closes it with, such as how long this run
/// held Studio.
fn without_notes(text: &str) -> &str {
    let mut text = text.trim_end();
    while let Some((before, last)) = text.rsplit_once('\n')
        && (last.starts_with("note: ")
            || last.starts_with(SOUND)
            || last.starts_with(shortage::MARK))
    {
        text = before;
    }
    text
}

/// The commands whose answers 0.7.7 gave with more words.
const ACTS: [&str; 5] = ["inp", "input", "dev", "device", "studio-device"];

/// Leaves out what 0.7.7 said of an input and of a device beyond what this
/// version does, so that a check kept with it still compares.
fn retire(answer: &mut serde_json::Map<String, Value>) {
    if answer.remove("action") == Some("stop".into()) && !answer.contains_key("clients") {
        answer.insert("device".into(), "off".into());
    }
    for key in [
        "actions",
        "alreadyStopped",
        "playRunning",
        "scalingMode",
        "simulating",
        "verifiedClicks",
    ] {
        answer.remove(key);
    }
    if let Some(keys) = answer
        .get_mut("keysObserved")
        .and_then(Value::as_object_mut)
    {
        keys.retain(|_, observed| *observed != Value::Bool(true));
        if keys.is_empty() {
            answer.remove("keysObserved");
        }
    }
    if let Some(input) = answer.remove("inputCapabilities") {
        answer.insert("touch".into(), input["touch"].clone());
    }
    if let Some(device) = answer.get_mut("device").filter(|device| device.is_object()) {
        *device = device["name"].take();
    }
}

/// A kept answer in the words of this version.
fn in_todays_words(args: &[String], answer: &str) -> String {
    if !step_subcommand(args).is_some_and(|(_, command)| ACTS.contains(&command)) {
        return without_notes(answer).to_owned();
    }
    let quoted = format!("\"{VARIES}\"");
    let answer = answer.replace(&format!(":{VARIES}"), &format!(":{quoted}"));
    facts(args, &answer).replace(&quoted, VARIES)
}

/// A key Renium adds about the run itself.
fn passing(key: &str, value: &Value) -> bool {
    key.ends_with("Seconds")
        || key.ends_with("Ms")
        || matches!(
            key,
            "ok" | "nextSeq"
                | "scanned"
                | "matched"
                | "runtimeId"
                | "launchNonce"
                | "pid"
                | "shot"
                | "framesReview"
                | "video"
                | "stillMoving"
        )
        || value.as_str().is_some_and(is_image_file_name)
}

fn tokens(text: &str) -> Vec<&str> {
    static TOKEN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)<varies>|[\w.+-]+|\s+|.").unwrap());
    TOKEN.find_iter(text).map(|token| token.as_str()).collect()
}

/// Whether `text` is `pattern` with anything where the pattern varies.
fn covers(pattern: &[&str], text: &[&str]) -> bool {
    let parts = pattern.split(|token| *token == VARIES).collect::<Vec<_>>();
    let [first, between @ .., last] = parts.as_slice() else {
        return pattern == text;
    };
    let Some(mut rest) = text.strip_prefix(*first) else {
        return false;
    };
    for part in between.iter().filter(|part| !part.is_empty()) {
        let Some(at) = rest.windows(part.len()).position(|run| run == *part) else {
            return false;
        };
        rest = &rest[at + part.len()..];
    }
    rest.ends_with(last)
}

fn differing<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<DiffOp> {
    similar::capture_diff_slices(Algorithm::Myers, old, new)
}

/// `first` with every part that `second` has otherwise left open.
pub(super) fn varying(first: &str, second: &str) -> String {
    let (old, new) = (tokens(first), tokens(second));
    let mut out = Vec::new();
    for op in differing(&old, &new) {
        if op.tag() == DiffTag::Equal {
            out.extend_from_slice(&old[op.old_range()]);
        } else if out.last() != Some(&VARIES) {
            out.push(VARIES);
        }
    }
    out.concat()
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct Compared {
    pub(super) differences: Vec<String>,
    /// What the kept answer held where the new one shows that it varies.
    pub(super) varied: Vec<String>,
    /// The kept answer, and the new one, with those parts left open.
    pub(super) kept: String,
    pub(super) seen: String,
}

pub(super) fn compare(kept: &str, seen: &str) -> Compared {
    let (old, new) = (tokens(kept), tokens(seen));
    if covers(&old, &new) {
        return Compared {
            kept: kept.to_owned(),
            seen: kept.to_owned(),
            ..Compared::default()
        };
    }
    let mut compared = Compared::default();
    for op in differing(&old, &new) {
        let (before, after) = (&old[op.old_range()], &new[op.new_range()]);
        let (mut left, mut right) = (before, after);
        if op.tag() != DiffTag::Equal {
            if covers(after, before) {
                left = after;
                compared.varied.push(described(&old, op.old_range(), None));
            } else if covers(before, after) {
                right = before;
            } else {
                let now = Some(after.concat());
                compared
                    .differences
                    .push(described(&old, op.old_range(), now.as_deref()));
            }
        }
        compared.kept.push_str(&left.concat());
        compared.seen.push_str(&right.concat());
    }
    compared
}

/// `Coins 40 -> 0`: the word the value stands behind, and the values.
fn described(old: &[&str], at: Range<usize>, now: Option<&str>) -> String {
    let word = |token: &str| token.chars().any(char::is_alphanumeric);
    let label = old[..at.start].iter().rposition(|token| word(token));
    let label = label.filter(|label| {
        let between = old[label + 1..at.start].concat();
        between.contains([':', '=', ' ']) && between.chars().all(|c| "\"':= ".contains(c))
    });
    let before = cut(&old[at].concat(), 80);
    let change = match now.map(|now| cut(now, 80)) {
        None => before,
        Some(now) if before.is_empty() => format!("+ {now}"),
        Some(now) if now.is_empty() => format!("- {before}"),
        Some(now) => format!("{before} -> {now}"),
    };
    match label {
        Some(label) if now.is_none() => old[label].to_owned(),
        Some(label) => format!("{} {change}", old[label]),
        None => change,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_owned).collect()
    }

    #[test]
    fn a_check_reads_back_as_it_was_written() {
        let line = |args: &[&str], stdin: Option<&str>, answer: Option<&str>| Line {
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            stdin: stdin.map(str::to_owned),
            answer: answer.map(str::to_owned),
        };
        let check = Check {
            name: "buy".into(),
            proves: "buying: takes the price".into(),
            values: vec![
                ("item".into(), "Big Dog's".into()),
                ("price".into(), "50".into()),
            ],
            place: "lobby 42".into(),
            folder: "places/lobby".into(),
            errors: vec!["Shop:12: no `Coins`: nil".into()],
            steps: vec![
                line(&["play", "-s"], None, Some("")),
                line(
                    &[
                        "l",
                        "--server",
                        "local a = 'x'\n\n# not a note\nreturn \"a\\n\", 'C:\\d'",
                    ],
                    None,
                    Some("a\n\n| b\n  <varies>"),
                ),
                line(&["lc", "-", ""], Some("return 'it''s'\n> 1\n"), None),
                line(
                    &["inp", "click", "a b"],
                    Some("say \"hi\""),
                    Some("{\"n\":1}"),
                ),
            ],
        };
        for text in [check.text(), check.text().replace('\n', "\r\n")] {
            let read = read_steps(&text).unwrap();
            let read = Check {
                name: "buy".into(),
                ..read
            };
            assert_eq!(read, check, "{text}");
        }
    }

    #[test]
    fn steps_read_as_a_shell_reads_them() {
        let read = read_steps(
            "# a note\nrbx play -s\n\nlc \"return \\\"a\\\"\" 1\n> inp click Shop\\ A \\\n  wait 1\nl 'return 1,\n 2'",
        )
        .unwrap();
        let steps = read.steps.into_iter().map(|step| step.args);
        assert_eq!(
            steps.collect::<Vec<_>>(),
            [
                vec!["play", "-s"],
                vec!["lc", "return \"a\"", "1"],
                vec!["inp", "click", "Shop A", "wait", "1"],
                vec!["l", "return 1,\n 2"],
            ]
        );
        assert!(read_steps("l 'return 1").unwrap_err().contains("closed"));
    }

    #[test]
    fn an_error_is_known_by_its_message() {
        let text = "3\n[error] server: Shop:12: no pet 1234567 (x5)\n  Script 'Shop', Line 9\n[error] client, your a.luau: a.luau:3: no\n[error] server, again: Shop:12: no pet 1234567 (x50)\n[error] Shop:12: no pet 7654321 (x2) (+3 similar: 1, 2)\nend";
        let keys = errors(text);
        assert_eq!(keys.len(), 4);
        assert!(keys[0].ends_with("Line 9"));
        let keys = keys.iter().map(|error| error_key(error));
        let shop = || Some("Shop:12: no pet 0".to_owned());
        assert_eq!(
            keys.collect::<Vec<_>>(),
            [shop(), Some("a.luau:3: no".into()), None, shop()]
        );
        assert_eq!(facts(&words("l x"), text), "3\nend");
    }

    #[test]
    fn a_keep_text_is_a_name_values_and_what_it_proves() {
        for (text, call, proves) in [
            ("shop", "shop", ""),
            ("Shop: it opens", "shop", "it opens"),
            ("shop: the pet's item=3", "shop", "the pet's item=3"),
            ("shop it opens", "shop", "it opens"),
            (
                "buy item=Dog price=50: takes it",
                "buy item=Dog price=50",
                "takes it",
            ),
            ("buy item='Big Dog': x", "buy item='Big Dog'", "x"),
        ] {
            let check = read_keep(text).unwrap();
            assert_eq!(
                (check.call().as_str(), check.proves.as_str()),
                (call, proves)
            );
        }
        for text in ["", "3", "a/b", ": x"] {
            assert!(read_keep(text).is_err(), "{text}");
        }
        let value = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        let asked = read_names(&["Shop".into(), "buy item=Dog".into(), "price=5 0".into()]);
        assert_eq!(
            asked.unwrap(),
            [
                ("shop".into(), vec![]),
                (
                    "buy".into(),
                    vec![value("item", "Dog"), value("price", "5 0")]
                ),
            ]
        );
        assert!(read_names(&["item=Dog".into()]).is_err());
    }

    #[test]
    fn only_what_two_runs_agree_on_is_a_difference() {
        for (kept, first, second, differences, seen) in [
            (
                r#"{"Coins":40,"at":1.5}"#,
                r#"{"Coins":0,"at":2.5}"#,
                r#"{"Coins":0,"at":3.5}"#,
                &["Coins 40 -> 0"][..],
                r#"{"Coins":0,"at":<varies>}"#,
            ),
            (
                r#"{"Coins":40,"at":<varies>}"#,
                r#"{"Coins":40,"at":[1,2]}"#,
                r#"{"Coins":40,"at":[3]}"#,
                &[],
                r#"{"Coins":40,"at":<varies>}"#,
            ),
            ("40", "0", "0", &["40 -> 0"], "0"),
            (
                "[\"Dog\"]",
                "[\"Dog\",\"Cat\"]",
                "[\"Dog\",\"Cat\"]",
                &["+ ,\"Cat\""],
                "[\"Dog\",\"Cat\"]",
            ),
            (
                "Coins 40 Pets 1",
                "Coins 40 Pets 1",
                "Coins 9 Pets 1",
                &[],
                "Coins <varies> Pets 1",
            ),
        ] {
            let compared = compare(kept, &varying(first, second));
            assert_eq!(compared.differences, differences, "{kept}");
            assert_eq!(compared.seen, seen, "{kept}");
            assert!(
                compare(&compared.seen, first).differences.is_empty(),
                "{kept}"
            );
            assert!(
                compare(&compared.seen, second).differences.is_empty(),
                "{kept}"
            );
        }
        let compared = compare("at <varies>, Coins 40", "at 3, Coins 50");
        assert_eq!(compared.differences, ["Coins 40 -> 50"]);
        assert_eq!(compare("Coins 40", "Coins <varies>").varied, ["Coins"]);
    }

    #[test]
    fn an_answer_keeps_what_the_game_said() {
        for (command, text, expected) in [
            (
                "l --server return(1)",
                "{\"pid\":1}\nhint: write less",
                "{\"pid\":1}",
            ),
            (
                "lc -f a.luau",
                "[print] note: mine\n{\"isPut\":true}\nnote: {\"warning\":\"Chunk held Studio for 2.10s\"}\nhint: write less",
                "[print] note: mine\n{\"isPut\":true}",
            ),
            ("wait 5s", "{\"ok\":true,\"waitedSeconds\":5.0}", ""),
            (
                "wait -p 1 X --result Y",
                "{\"elapsedSeconds\":1.2,\"ok\":true,\"result\":{\"roundSeconds\":9}}",
                "{\"result\":{\"roundSeconds\":9}}",
            ),
            (
                "inp -p 1 click Shop --shot",
                "{\"actions\":1,\"shot\":\"C:/t/a.png\",\"stillMoving\":[\"Shop.Icon\"],\"verifiedClicks\":1}",
                "",
            ),
            (
                "inp -p 1 key W",
                "{\"actions\":1,\"changed\":\"nothing\",\"keysObserved\":{\"W\":true},\"verifiedClicks\":0}",
                "{\"changed\":\"nothing\"}",
            ),
            (
                "dev off",
                "{\"action\":\"stop\",\"alreadyStopped\":false,\"inputCapabilities\":{\"mouse\":true,\"touch\":false},\"ok\":true,\"playRunning\":true,\"simulating\":false,\"viewport\":{\"height\":7,\"width\":9}}",
                "{\"device\":\"off\",\"touch\":false,\"viewport\":{\"height\":7,\"width\":9}}",
            ),
            ("sc -p 1", "{\"height\":849,\"path\":\"a.png\"}", ""),
            (
                "sc --same-as a.png",
                "{\"path\":\"b.png\",\"same\":true}",
                "{\"same\":true}",
            ),
            (
                "play -s --until X",
                "{\"clients\":1,\"launchNonce\":\"play-1\",\"ok\":true,\"until\":\"true\",\"untilSeconds\":0.5}\nserver console:\n[error] no\n  at Shop:3\nclient console:\n[print] hi\n[player] Ann died\n[sound] Horn: cut off\n[memory] Only 1.2 of 32 GB",
                "{\"until\":\"true\"}\nclient console:\n[print] hi",
            ),
            (
                "ui -p 1",
                "{\"items\":[{\"id\":\"0_1\",\"p\":\"Shop\"}]}",
                "{\"items\":[{\"p\":\"Shop\"}]}",
            ),
            (
                "co",
                "{\"matched\":2,\"nextSeq\":9}\n[print] a",
                "[print] a",
            ),
        ] {
            assert_eq!(facts(&words(command), text), expected, "{command}");
        }
        let long = "x".repeat(LONGEST_ANSWER + 9);
        let kept = facts(&words("l x"), &long);
        assert!(kept.len() < long.len() + 100);
        assert_ne!(kept, facts(&words("l x"), &(long + "y")));
    }
}
