//! Checks kept by name. `RENIUM/checks/NAME.txt` holds the steps of a batch
//! that worked as command lines, each followed by what it answered.
use std::collections::{BTreeMap, HashMap};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::Result;
use regex::Regex;
use serde_json::{Map, Value, json};
use similar::{Algorithm, DiffTag};

use super::step_subcommand;
use crate::automation::PLACE_NOT_SAVED;
use crate::daemon::{questions, shortage};
use crate::project::config::try_resolve_project_path;
use crate::project::experience::{find_experience_root, resolve_experience_place};
use crate::studio::automation::{WAITS, is_of_roblox};
use crate::system::captures::is_image_file_name;
use crate::system::files::canonical_path;

/// Stands in a kept answer for a part that is another one in each run of the
/// same game, such as an id.
const VARIES: &str = "<varies>";
pub(super) const RENIUM: &str = env!("CARGO_PKG_VERSION");
pub(super) const FOLDER: &str = "RENIUM/checks";
const LONGEST_ANSWER: usize = 20_000;

pub(super) type Values = Vec<(String, String)>;

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Line {
    pub(super) args: Vec<String>,
    pub(super) stdin: Option<String>,
    pub(super) answer: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Check {
    pub(super) name: String,
    pub(super) proves: String,
    pub(super) values: Values,
    /// The alias and the place id, for the day the alias is another one.
    pub(super) place: String,
    pub(super) folder: String,
    /// The version of Renium that kept the answers; none before 0.8.0, which
    /// left open what differed once without saying so.
    pub(super) renium: String,
    /// The errors that came with the kept answers, by `error_key`.
    pub(super) errors: Vec<String>,
    /// What came with the kept answers and is up to chance as well, by name:
    /// the sounds an input played and what went from the world meanwhile.
    pub(super) also: Vec<String>,
    pub(super) steps: Vec<Line>,
}

/// The project folder that keeps the checks for `cwd`: the experience, whose
/// places share them, or the project.
pub(crate) fn root(cwd: &Path) -> Option<PathBuf> {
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
pub(crate) fn read_names(words: &[String]) -> Result<Vec<(String, Values)>, String> {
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

pub(crate) fn shown(args: &[String]) -> String {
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
                "renium" => check.renium = value.to_owned(),
                "error" => check.errors.push(value.to_owned()),
                "also" => check.also.push(value.to_owned()),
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
            came_with(&step.args, answer).add_to(&mut check.also);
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
            ("renium", &self.renium),
        ] {
            if !value.is_empty() {
                out.push_str(&format!("# {key}: {value}\n"));
            }
        }
        for error in &self.errors {
            out.push_str(&format!("# error: {error}\n"));
        }
        for name in &self.also {
            out.push_str(&format!("# also: {name}\n"));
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

/// Luau that the checks of a project run, and the file it stands in.
pub(crate) struct Chunk {
    pub(crate) file: PathBuf,
    /// Each line is where the file has it.
    pub(crate) text: String,
}

/// The Luau of the kept checks that run in this project: scripts their steps
/// name, and what their steps hold themselves and has a `require`.
pub(crate) fn chunks(project: &Path) -> Vec<Chunk> {
    let mut chunks = Vec::new();
    of_project(project, |check, file, written| {
        let mut at = 0;
        for step in &check.steps {
            at += written[at..].find("\n> ").map_or(0, |found| found + 1);
            for text in step.args.iter().chain(&step.stdin) {
                if !text.contains("require") {
                    continue;
                }
                let begins = text.trim_start();
                let above = text[..text.len() - begins.len()].matches('\n').count();
                let first = begins.lines().next().unwrap_or_default();
                let place = at + written[at..].find(first).unwrap_or_default();
                let lines = written[..place].matches('\n').count().saturating_sub(above);
                chunks.push(Chunk {
                    file: file.to_path_buf(),
                    text: "\n".repeat(lines) + text,
                });
            }
        }
        chunks.extend(named_scripts(&check).map(|(file, text)| Chunk { file, text }));
    });
    chunks.dedup_by(|one, other| one.file == other.file && one.text == other.text);
    chunks
}

/// The kept checks that run in this project, with empty lines for their
/// answers, and the scripts outside of `source` that their steps name.
pub(crate) fn texts(project: &Path, source: &Path) -> Vec<(PathBuf, String)> {
    let mut texts = BTreeMap::new();
    of_project(project, |check, file, written| {
        let asked = written.split('\n');
        let asked = asked.map(|line| if line.starts_with('|') { "" } else { line });
        texts.insert(file.to_path_buf(), asked.collect::<Vec<_>>().join("\n"));
        texts.extend(named_scripts(&check).filter(|(file, _)| !file.starts_with(source)));
    });
    texts.into_iter().collect()
}

/// The scripts the steps of a check name, which `folder` holds in whole here.
fn named_scripts(check: &Check) -> impl Iterator<Item = (PathBuf, String)> {
    let named = check.steps.iter().flat_map(|step| &step.args);
    named.filter_map(|word| {
        let file = word.split_once('=').map_or(&**word, |(_, file)| file);
        let is_script = file.ends_with(".luau") || file.ends_with(".lua");
        let file = canonical_path(&Path::new(&check.folder).join(file));
        let file = file.ok().filter(|_| is_script)?;
        let text = std::fs::read_to_string(&file).ok()?;
        Some((file, text))
    })
}

/// Gives each kept check that runs in this project with its file and what is
/// written there. Its folder is the whole path here.
fn of_project(project: &Path, mut take: impl FnMut(Check, &Path, &str)) {
    let Ok(project) = canonical_path(project) else {
        return;
    };
    let Some(root) = root(&project) else {
        return;
    };
    let mut places = HashMap::new();
    for mut check in all(&root) {
        let folder = root.join(&check.folder);
        let place = check.place.split(' ').next().unwrap_or_default();
        let runs_here = if place.is_empty() || root == project {
            folder.starts_with(&project) || project.starts_with(&folder)
        } else {
            *places.entry(place.to_owned()).or_insert_with(|| {
                let place = resolve_experience_place(&root, Some(place)).ok().flatten();
                place.is_some_and(|place| canonical_path(&place.root).ok() == Some(project.clone()))
            })
        };
        let file = root.join(FOLDER).join(format!("{}.txt", check.name));
        if runs_here && let Ok(written) = std::fs::read_to_string(&file) {
            check.folder = folder.to_string_lossy().into_owned();
            take(check, &file, &written.replace("\r\n", "\n"));
        }
    }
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

pub(crate) fn find(root: Option<&Path>, name: &str) -> Result<Check, String> {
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
/// told again, or that a script of Roblox's own raised.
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
    let counts = !again && !is_of_roblox(&key[2]);
    counts.then(|| ID.replace_all(key[2].trim(), "0").into_owned())
}

/// Whether an answer is what a chunk returned.
fn returns_luau(args: &[String]) -> bool {
    let command = step_subcommand(args).map_or("", |(_, command)| command);
    matches!(command, "l" | "lc" | "exec-luau" | "exec-client-luau")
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
            PLACE_NOT_SAVED,
            SOUND,
            WAITS,
            shortage::MARK,
            questions::MARK,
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
    let read = match returns_luau(args) {
        true => None,
        false => values.next().and_then(Result::ok),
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
                        leave_chance_out(&mut answer);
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

/// What an answer says is wrong with sounds, and with the computer's memory.
pub(super) fn sounds(args: &[String], text: &str) -> Vec<String> {
    static HEARD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""wrong with the sounds: ([^"]*)""#).unwrap());
    let marks = [SOUND, shortage::MARK];
    let lines = text.lines().map(str::trim_end);
    let lines = lines.filter(|line| marks.iter().any(|mark| line.starts_with(mark)));
    let of_input = HEARD.captures_iter(text).filter(|_| acts(args));
    let of_input = of_input.flat_map(|told| told.get(1).unwrap().as_str().split("; "));
    // One fault may hold the mark between two, as "in its loop; fade it out".
    let mut faults = Vec::<String>::new();
    for part in of_input {
        match faults.last_mut() {
            Some(last) if !part.contains(": ") => *last = format!("{last}; {part}"),
            _ => faults.push(format!("{SOUND}{part}")),
        }
    }
    lines.map(str::to_owned).chain(faults).collect()
}

/// The first few faults of sounds, each once, and the last word on memory.
pub(super) fn shortened(told: &[String]) -> Vec<&str> {
    const NAMED: usize = 3;
    let (mut sounds, mut memory) = (Vec::new(), None);
    for line in told {
        if line.starts_with(shortage::MARK) {
            memory = Some(line.as_str());
        } else if !sounds.contains(&line.as_str()) {
            sounds.push(line.as_str());
        }
    }
    if sounds.len() > NAMED {
        sounds.truncate(NAMED);
        sounds.push("[sound] and more: `rbx rs -p 1` lists them all in `soundsWrong`");
    }
    sounds.extend(memory);
    sounds
}

/// What stands in `changed` of an input beside what it did on the screen and
/// to the player: which sound plays and what goes from the world is often up
/// to chance, and with it how much of the rest the list has room for.
const CHANCE: &str = r#"(?:played |wrong with the sounds: |gone from the world: )(?:[^"\\]|\\.)*|\+\d+ more|(?:[^"\\]|\\.)* health (?:[^"\\]|\\.)* -> 'gone'"#;

/// The parts of answers that are up to chance, by name.
#[derive(Debug, Default)]
pub(super) struct ByChance {
    pub(super) names: Vec<String>,
    /// An answer had no room for all of them.
    pub(super) is_cut: bool,
}

impl ByChance {
    pub(super) fn add_to(self, names: &mut Vec<String>) {
        for name in self.names {
            if !names.iter().any(|known| alike(known) == alike(&name)) {
                names.push(name);
            }
        }
    }
}

/// `Take2` and `Take3` are the same sound in this.
pub(super) fn alike(name: &str) -> String {
    name.replace(|letter: char| letter.is_ascii_digit(), "")
}

/// What came with an answer and is up to chance as well.
pub(super) fn came_with(args: &[String], answer: &str) -> ByChance {
    match acts(args) {
        true => by_chance(answer),
        false => ByChance::default(),
    }
}

/// The sounds that an input played near the player, and what went from the
/// world meanwhile.
fn by_chance(answer: &str) -> ByChance {
    static TOLD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#""(played|gone from the world:) ([^"]*)""#).unwrap());
    static AWAY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(\d+)(?:-\d+)? studs away").unwrap());
    const NEAR: u32 = 40;
    let mut found = ByChance::default();
    for told in TOLD.captures_iter(answer) {
        let played = &told[1] == "played";
        for part in told[2].split(if played { "; " } else { ", " }) {
            if part.starts_with('+') {
                found.is_cut = true;
                continue;
            }
            let name = if played {
                let Some((name, how)) = part.split_once(": ") else {
                    continue;
                };
                let away = AWAY.captures(how).and_then(|away| away[1].parse().ok());
                if away.is_some_and(|away: u32| away > NEAR) {
                    continue;
                }
                let name = name.split_once(" and ").map_or(name, |(name, _)| name);
                format!("played {name}")
            } else {
                format!("gone from the world: {part}")
            };
            if !name.contains('<') {
                found.names.push(name);
            }
        }
    }
    found
}

/// Takes out of what an input changed all that is up to chance. What is left
/// reads the same whether something of that came or not.
fn leave_chance_out(answer: &mut Map<String, Value>) {
    static PART: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!("^(?:{CHANCE})$")).unwrap());
    const NOTHING: [&str; 2] = [
        "nothing on screen or on the player",
        "nothing but what changes by itself",
    ];
    let Some(changed) = answer.get_mut("changed") else {
        return;
    };
    let selected = |told: &str| match told.find("selected ") {
        Some(at) => json!(["nothing", &told[at..]]),
        None => json!(["nothing"]),
    };
    if let Some(told) = changed.as_str() {
        if NOTHING.iter().any(|nothing| told.starts_with(nothing)) {
            *changed = selected(told);
        }
    } else if let Some(parts) = changed.as_array_mut() {
        parts.retain(|part| !part.as_str().is_some_and(|part| PART.is_match(part)));
        let only = match parts.as_slice() {
            [] => Some(""),
            [one] => one.as_str().filter(|one| one.starts_with("selected ")),
            _ => None,
        };
        if let Some(only) = only {
            *changed = selected(only);
        }
    }
}

/// A text without the lines Renium closes it with, such as how long this run
/// held Studio.
fn without_notes(text: &str) -> &str {
    let mut text = text.trim_end();
    while let Some((before, last)) = text.rsplit_once('\n')
        && (last.starts_with("note: ")
            || last == PLACE_NOT_SAVED
            || last.starts_with(SOUND)
            || last.starts_with(shortage::MARK)
            || last.starts_with(questions::MARK))
    {
        text = before;
    }
    text
}

/// The commands whose answers 0.7.7 gave with more words, and those that say
/// what an input changed.
const ACTS: [&str; 9] = [
    "inp",
    "input",
    "pr",
    "press",
    "ty",
    "type",
    "dev",
    "device",
    "studio-device",
];

fn acts(args: &[String]) -> bool {
    step_subcommand(args).is_some_and(|(_, command)| ACTS.contains(&command))
}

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
    // Where the open places leave no JSON to read.
    static PART: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r#","(?:{CHANCE})"|"(?:{CHANCE})",?"#)).unwrap());
    if !acts(args) {
        return without_notes(answer).to_owned();
    }
    let answer = without_quotes(&facts(args, &in_quotes(answer)));
    match answer.contains(VARIES) {
        true => PART.replace_all(&answer, "").into_owned(),
        false => answer,
    }
}

/// A kept answer that reads as JSON where it has open places.
fn in_quotes(answer: &str) -> String {
    static OPEN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"([:\[,])({VARIES}|{RANGE})")).unwrap());
    OPEN.replace_all(answer, "$1\"$2\"").into_owned()
}

fn without_quotes(answer: &str) -> String {
    static QUOTED: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!("\"({VARIES}|{RANGE})\"")).unwrap());
    QUOTED.replace_all(answer, "$1").into_owned()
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
        LazyLock::new(|| Regex::new(&format!(r"(?s){VARIES}|{RANGE}|[\w.+-]+|\s+|.")).unwrap());
    TOKEN.find_iter(text).map(|token| token.as_str()).collect()
}

const NUMBER: &str = r"[+-]?\d+(?:\.\d+)?(?:e[+-]?\d+)?";

/// Stands in a kept answer for a number that is another one in each run:
/// `<12.4..14.1>`, with its unit where it has one.
const RANGE: &str = r"<[+-]?\d+(?:\.\d+)?\.\.[+-]?\d+(?:\.\d+)?[a-z]{0,3}>";

/// A number, or a range of them.
struct Span<'a> {
    low: f64,
    high: f64,
    whole: bool,
    unit: &'a str,
}

impl<'a> Span<'a> {
    fn of(token: &'a str) -> Option<Self> {
        static SPAN: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(&format!(
                r"^<?({NUMBER})(?:\.\.({NUMBER}))?([a-z]{{0,3}})>?$"
            ))
            .unwrap()
        });
        let found = SPAN.captures(token)?;
        let low = found[1].parse().ok()?;
        let high = found.get(2).map(|high| high.as_str().parse());
        Some(Self {
            low,
            high: high.transpose().ok()?.unwrap_or(low),
            whole: !token.replace("..", "").contains('.') && !found[1].contains('e'),
            unit: found.get(3)?.as_str(),
        })
    }
}

/// Whether a part of an answer is the kept one, or in its range.
fn fits(kept: &str, seen: &str) -> bool {
    kept == seen
        || kept.starts_with('<')
            && Span::of(kept)
                .zip(Span::of(seen))
                .is_some_and(|(range, seen)| {
                    range.unit == seen.unit && (range.low..=range.high).contains(&seen.low)
                })
}

/// Whether `text` is `pattern` with anything where the pattern varies.
fn covers(pattern: &[&str], text: &[&str]) -> bool {
    let fit = |part: &[&str], run: &[&str]| {
        part.len() == run.len() && part.iter().zip(run).all(|(part, run)| fits(part, run))
    };
    let parts = pattern.split(|token| *token == VARIES).collect::<Vec<_>>();
    let [first, between @ .., last] = parts.as_slice() else {
        return fit(pattern, text);
    };
    let Some((start, mut rest)) = text.split_at_checked(first.len()) else {
        return false;
    };
    for part in between.iter().filter(|part| !part.is_empty()) {
        let Some(at) = rest.windows(part.len()).position(|run| fit(part, run)) else {
            return false;
        };
        rest = &rest[at + part.len()..];
    }
    let end = rest.len().checked_sub(last.len());
    fit(first, start) && end.is_some_and(|end| fit(last, &rest[end..]))
}

/// One place of an answer that is open from now on, from what stood there. A
/// number becomes a range and anything else is left out. `by_nature` it is
/// only opened where chance alone explains it: numbers close together, long
/// ids and times.
fn opened_place(parts: [&str; 3], by_nature: bool) -> Option<String> {
    static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9a-fA-F-]{16,}|\d{9,}").unwrap());
    let [kept, first, second] = parts;
    if kept == first && first == second || kept == VARIES {
        return Some(kept.to_owned());
    }
    if by_nature && (kept == first || first == second || second == kept) {
        return None;
    }
    let spans = parts.iter().filter_map(|part| Span::of(part));
    let spans = spans.collect::<Vec<_>>();
    if spans.len() == parts.len() && spans.iter().all(|span| span.unit == spans[0].unit) {
        let mut low = spans.iter().map(|span| span.low).fold(f64::MAX, f64::min);
        let mut high = spans.iter().map(|span| span.high).fold(f64::MIN, f64::max);
        let whole = spans.iter().all(|span| span.whole);
        let size = low.abs().max(high.abs());
        let close = (size / 10.0).max(0.1);
        let is_measured = !whole || (100.0..1e8).contains(&size);
        if !by_nature || is_measured && high - low <= close {
            let margin = ((high - low) / 2.0).max(close);
            let (margin, digits) = if whole {
                (margin.floor(), 1.0)
            } else {
                (margin, 1e3)
            };
            let least = if low < 0.0 { f64::MIN } else { 0.0 };
            low = ((low - margin) * digits).round().max(least) / digits;
            high = ((high + margin) * digits).round() / digits;
            return Some(format!("<{low}..{high}{}>", spans[0].unit));
        }
    }
    let [kept, first, second] = parts.map(|part| ID.replace_all(part, "0"));
    let ids = kept == first && first == second;
    (ids || !by_nature).then(|| VARIES.to_owned())
}

fn opened(parts: [&[&str]; 3], by_nature: bool) -> Option<String> {
    let [kept, first, second] = parts;
    if kept.len() != first.len() || first.len() != second.len() {
        return (!by_nature).then(|| VARIES.to_owned());
    }
    (0..kept.len())
        .map(|at| opened_place(parts.map(|part| part[at]), by_nature))
        .collect()
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct Compared {
    /// What neither run has as it was kept.
    pub(super) differences: Vec<String>,
    /// Some of that is not the same in both runs.
    pub(super) unsteady: bool,
    /// What one run had otherwise and the other as it was kept.
    pub(super) once: Vec<String>,
    /// What varies by nature, as it is kept from now on.
    pub(super) varied: Vec<String>,
    /// The kept answer, and the new one, with what varies left open.
    pub(super) kept: String,
    pub(super) seen: String,
}

/// Compares a kept answer with those of two runs, or twice with the one there
/// is.
pub(super) fn compare(kept: &str, first: &str, second: &str) -> Compared {
    let (old, one, two) = (tokens(kept), tokens(first), tokens(second));
    if covers(&old, &one) && covers(&old, &two) {
        return Compared {
            kept: kept.to_owned(),
            seen: kept.to_owned(),
            ..Compared::default()
        };
    }
    let mut compared = Compared::default();
    let (in_one, in_two) = (same_in(&old, &one), same_in(&old, &two));
    let ends = [old.len(), one.len(), two.len()];
    let mut from = [0; 3];
    while from != ends {
        let next = (from[0]..old.len()).find_map(|at| Some([at, in_one[at]?, in_two[at]?]));
        let to = next.unwrap_or(ends);
        if to == from {
            compared.kept.push_str(old[from[0]]);
            compared.seen.push_str(old[from[0]]);
            from = from.map(|at| at + 1);
            continue;
        }
        let at = from[0]..to[0];
        let runs = [&one[from[1]..to[1]], &two[from[2]..to[2]]];
        let (kept, seen) = compared.place(&old, at, runs);
        compared.kept.push_str(&kept);
        compared.seen.push_str(&seen);
        from = to;
    }
    compared
}

/// For each part of a kept answer where a run has it.
fn same_in(old: &[&str], run: &[&str]) -> Vec<Option<usize>> {
    let mut same = vec![None; old.len()];
    for op in similar::capture_diff_slices(Algorithm::Myers, old, run) {
        if op.tag() == DiffTag::Equal {
            for (at, there) in op.old_range().zip(op.new_range()) {
                same[at] = Some(there);
            }
        }
    }
    same
}

impl Compared {
    /// Judges one place where the answers differ, and gives how it is kept
    /// and how it would be if the runs are right.
    fn place(&mut self, old: &[&str], at: Range<usize>, runs: [&[&str]; 2]) -> (String, String) {
        let [first, second] = runs;
        let before = &old[at.clone()];
        let kept = before.concat();
        match runs.map(|run| covers(before, run)) {
            [true, true] => return (kept.clone(), kept),
            [false, false] => {}
            [as_kept, _] => {
                let other = if as_kept { second } else { first };
                self.once.push(described(old, at, &other.concat()));
                return (kept.clone(), kept);
            }
        }
        if first == second {
            self.differences.push(described(old, at, &first.concat()));
            return (kept, first.concat());
        }
        if let Some(open) = opened([before, first, second], true) {
            self.varied.push(described(old, at, &open));
            return (open.clone(), open);
        }
        self.unsteady = true;
        let then = match second {
            [] => "nothing".to_owned(),
            _ => cut(&second.concat(), 80),
        };
        let told = described(old, at, &first.concat());
        self.differences.push(format!("{told}, then {then}"));
        // A number outside of the range it was given has none, as a clock has.
        let had_range = before
            .iter()
            .any(|token| token.starts_with('<') && token.len() > 1);
        let seen = match had_range {
            true => VARIES.to_owned(),
            false => opened([first, first, second], false).unwrap_or_default(),
        };
        (kept, seen)
    }
}

/// Whether a kept answer leaves all of what a run gave open.
pub(super) fn is_open(kept: &str, seen: &str) -> bool {
    kept.trim() == VARIES && !seen.trim().is_empty()
}

/// The values that a kept answer leaves open and how they are now. What has no
/// name, or is long or another one in each run, proves nothing.
pub(super) fn left_open(kept: &str, first: &str, second: &str) -> Vec<String> {
    static VALUE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^([\w.]+) \? -> ([^<]{1,40})$").unwrap());
    if !kept.contains(VARIES) {
        return Vec::new();
    }
    let closed = compare(&kept.replace(VARIES, "?"), first, second);
    let values = closed.differences.iter().filter_map(|told| {
        let value = VALUE.captures(told)?;
        let steady = !value[2].contains(", then ");
        steady.then(|| format!("{} (now {})", &value[1], &value[2]))
    });
    values.collect()
}

/// A kept answer with the keys that only this version of Renium gives, and
/// their names. One with open places that do not read as JSON has no place for
/// them.
pub(super) fn with_news(args: &[String], kept: &str, seen: &str) -> Option<(String, Vec<String>)> {
    if returns_luau(args) {
        return None;
    }
    let object = |text: &str| serde_json::from_str::<Map<String, Value>>(text).ok();
    let mut answer = object(seen.lines().next()?)?;
    let (line, rest) = kept.split_once('\n').unwrap_or((kept, ""));
    let (mut had, rest) = match object(&in_quotes(line)) {
        Some(had) => (had, rest),
        None if line.contains(VARIES) => return None,
        None => (Map::new(), kept),
    };
    let news = answer.keys().filter(|key| !had.contains_key(*key));
    let news = news.cloned().collect::<Vec<_>>();
    for (key, value) in &mut answer {
        if let Some(kept) = had.remove(key) {
            *value = kept;
        }
    }
    if news.is_empty() || !had.is_empty() {
        return None;
    }
    let line = without_quotes(&Value::Object(answer).to_string());
    let rest = (!rest.is_empty()).then(|| format!("\n{rest}"));
    Some((line + &rest.unwrap_or_default(), news))
}

/// `Coins 40 -> 0`: the word the value stands behind, and the values.
fn described(old: &[&str], at: Range<usize>, now: &str) -> String {
    let word = |token: &str| token.chars().any(char::is_alphanumeric);
    let label = old[..at.start].iter().rposition(|token| word(token));
    let label = label.filter(|label| {
        let between = old[label + 1..at.start].concat();
        between.contains([':', '=', ' ']) && between.chars().all(|c| "\"':= ".contains(c))
    });
    let before = old[at].concat();
    let part = |text: &str| {
        let bare = text.trim_matches(|c: char| "\"',[]{} ".contains(c));
        cut(if bare.is_empty() { text } else { bare }, 80)
    };
    let (before, now) = match before.is_empty() || now.is_empty() {
        true => (part(&before), part(now)),
        false => (cut(&before, 80), cut(now, 80)),
    };
    let change = match (before.is_empty(), now.is_empty()) {
        (true, _) => format!("+ {now}"),
        (_, true) => format!("- {before}"),
        _ => format!("{before} -> {now}"),
    };
    match label {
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
    fn an_error_has_the_lines_of_its_stack_and_no_others() {
        let answer = "  \"Coins\": 40\n[error] Main:5: no Price\n  Script 'Main', Line 5\n[error] Shop:2: no Shop\ndone\n  \"Left\": 3";
        assert_eq!(
            errors(answer),
            [
                "[error] Main:5: no Price\n  Script 'Main', Line 5",
                "[error] Shop:2: no Shop"
            ]
        );
        let (_, rest) = split_errors(answer);
        assert_eq!(rest, ["  \"Coins\": 40", "done", "  \"Left\": 3"]);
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
            renium: RENIUM.into(),
            errors: vec!["Shop:12: no `Coins`: nil".into()],
            also: vec!["played Shop.Click".into()],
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
        let chat = "[error] SetCore: CoreGuiChatConnections has not been registered (Roblox's own chat, not the game)";
        let list = "[error] client 1: [Roblox][CoreGui.PlayerList] Requested module failed (+2 more in Roblox's own scripts)\n  Script 'CoreGui.PlayerList', Line 5";
        for error in [chat, list] {
            assert_eq!(error_key(error), None, "what no game can change");
        }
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
    fn the_luau_of_kept_checks_stands_where_their_files_have_it() {
        let root = canonical_path(&crate::tests::support::temp_dir("check-chunks")).unwrap();
        let write = |file: &str, text: &str| {
            std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            std::fs::write(root.join(file), text).unwrap();
        };
        write("renium.project.jsonc", "{}");
        write(
            "tools/probe.luau",
            "local Shop = require(game.Shop)\nShop.Open()",
        );
        let check = read_steps(
            "l --server 'local x = 1\nrequire(game.A).B()'\nl 'return 1'\nlc -f tools/probe.luau\nlc -\n< '\nrequire(game.C)'",
        );
        let check = Check {
            name: "shop".into(),
            ..check.unwrap()
        };
        check.save(&root).unwrap();
        let written = std::fs::read_to_string(root.join("RENIUM/checks/shop.txt")).unwrap();
        let chunks = chunks(&root);
        let of = |text: &str| {
            let chunk = chunks.iter().find(|chunk| chunk.text.contains(text));
            let chunk = chunk.unwrap();
            let line = chunk.text.lines().position(|line| line.contains(text));
            (chunk.file.strip_prefix(&root).unwrap(), line.unwrap())
        };
        assert_eq!(chunks.len(), 3);
        assert_eq!(of("Shop.Open"), (Path::new("tools/probe.luau"), 1));
        for text in ["game.A", "game.C"] {
            let line = written
                .lines()
                .position(|line| line.contains(text))
                .unwrap();
            assert_eq!(of(text), (Path::new("RENIUM/checks/shop.txt"), line));
        }
        std::fs::write(
            root.join("RENIUM/checks/shop.txt"),
            written.replace("return 1'\n", "return 1'\n| require\n"),
        )
        .unwrap();
        let texts = texts(&root, &root.join("src"));
        assert_eq!(texts.len(), 2);
        assert!(texts[0].1.contains("require(game.A)") && !texts[0].1.contains("| require"));
    }

    #[test]
    fn what_a_check_proves_is_never_left_open_by_itself() {
        let kept = r#"{"doubled":0,"at":1.55}"#;
        for (first, second, differences, once, varied, seen) in [
            (
                r#"{"doubled":1,"at":1.52}"#,
                r#"{"doubled":0,"at":1.61}"#,
                &[][..],
                &["doubled 0 -> 1"][..],
                &["at 1.55 -> <1.359..1.771>"][..],
                r#"{"doubled":0,"at":<1.359..1.771>}"#,
            ),
            (
                r#"{"doubled":1,"at":1.55}"#,
                r#"{"doubled":1,"at":1.55}"#,
                &["doubled 0 -> 1"],
                &[],
                &[],
                r#"{"doubled":1,"at":1.55}"#,
            ),
            (
                r#"{"doubled":1,"at":0.2}"#,
                r#"{"doubled":3,"at":9.4}"#,
                &["doubled 0 -> 1, then 3", "at 1.55 -> 0.2, then 9.4"],
                &[],
                &[],
                r#"{"doubled":<0..4>,"at":<0..14>}"#,
            ),
            (
                r#"{"doubled":"no","at":1.55}"#,
                r#"{"doubled":[3,4],"at":1.55}"#,
                &["doubled 0 -> \"no\", then [3,4]"],
                &[],
                &[],
                r#"{"doubled":<varies>,"at":1.55}"#,
            ),
        ] {
            let compared = compare(kept, first, second);
            assert_eq!(compared.differences, differences, "{first}");
            assert_eq!(compared.once, once, "{first}");
            assert_eq!(compared.varied, varied, "{first}");
            assert_eq!(compared.seen, seen, "{first}");
            let again = compare(&compared.seen, first, second);
            assert!(again.differences.is_empty(), "{first}: {again:?}");
            assert!(compared.kept.contains("\"doubled\":0,"), "{first}");
        }
    }

    #[test]
    fn what_varies_by_nature_is_told_and_stays_in_a_range() {
        for (kept, first, second, varied) in [
            (
                "id 1234567890",
                "id 9876543210",
                "id 5555555555",
                "id 1234567890 -> <varies>",
            ),
            (
                "Round_1f3c9a7e-22b0-4c1d Done",
                "Round_9b7de011-73aa-4f0e Done",
                "Round_00ab31cc-5d10-4a77 Done",
                "Round_1f3c9a7e-22b0-4c1d -> <varies>",
            ),
            (
                "took 0.53s",
                "took 0.5s",
                "took 0.56s",
                "took 0.53s -> <0.4..0.66s>",
            ),
            (
                "tick 1000",
                "tick 1010",
                "tick 1040",
                "tick 1000 -> <896..1144>",
            ),
            (
                "tick 1001",
                "tick 1010",
                "tick 1043",
                "tick 1001 -> <897..1147>",
            ),
        ] {
            let compared = compare(kept, first, second);
            assert_eq!(compared.varied, [varied]);
            assert!(compared.differences.is_empty(), "{kept}");
            for text in [kept, first, second] {
                assert_eq!(compare(&compared.kept, text, text).kept, compared.kept);
            }
        }
        let range = "took <0.4..0.66s>, 3 left";
        let slow = compare(range, "took 2.1s, 3 left", "took 2.1s, 3 left");
        assert_eq!(slow.differences, ["took <0.4..0.66s> -> 2.1s"]);
        for (kept, first, second) in [
            ("Coins 40", "Coins 41", "Coins 42"),
            ("Dog", "Cat", "Cow"),
            ("pets", "pets 1", "pets 1 2"),
            (
                "Round_1f3c9a7e-22b0-4c1d",
                "Round_9b7de011-73aa-4f0e",
                "Lobby",
            ),
            (range, "took 0.7s, 3 left", "took 0.71s, 3 left"),
        ] {
            let compared = compare(kept, first, second);
            let is_range = kept == range;
            assert_eq!(compared.seen == "took <varies>, 3 left", is_range, "{kept}");
            assert_eq!(compared.differences.len(), 1, "{kept}");
            assert_eq!((compared.kept.as_str(), compared.unsteady), (kept, true));
        }
    }

    #[test]
    fn what_stands_between_open_places_still_counts() {
        let kept = "took <varies> in Shop for <varies> coins";
        let same = compare(
            kept,
            "took 3 s in Shop for 40 coins",
            "took 4 s in Shop for 9 coins",
        );
        assert_eq!((same.kept.as_str(), same.seen.as_str()), (kept, kept));
        assert!(covers(
            &tokens(kept),
            &tokens("took 3 s in Shop for 40 coins")
        ));
        assert!(!covers(
            &tokens(kept),
            &tokens("took 3 s in Bank for 40 coins")
        ));
        let whole = compare("at 5", "at 5.0", "at 5.0");
        assert_eq!(whole.differences, ["at 5 -> 5.0"]);
    }

    #[test]
    fn what_earlier_versions_left_open_and_did_not_say_is_told() {
        let kept = r#"{"at":<varies>,"doubled":<varies>,"n":3}"#;
        let first = r#"{"at":[1,2],"doubled":0,"n":3}"#;
        let open = left_open(kept, first, first);
        assert_eq!(open, ["at (now [1,2])", "doubled (now 0)"]);
        let open = left_open(kept, first, r#"{"at":[1],"doubled":0,"n":3}"#);
        assert_eq!(open, ["doubled (now 0)"]);
        let asked = (r#"{"door":"?","n":1}"#, r#"{"door":"3","n":1}"#);
        for (kept, seen) in [(first, first), ("ok<varies>", "ok"), (VARIES, first), asked] {
            assert_eq!(left_open(kept, seen, seen), [""; 0], "{kept}");
        }
        let news = |command: &str, kept: &str, seen: &str| with_news(&words(command), kept, seen);
        let grown = news(
            "inp key W",
            "{\"changed\":<varies>,\"n\":<1..3>}\nclient console:\nhi",
            "{\"changed\":\"no\",\"n\":2,\"played\":[\"Step\"]}\nclient console:\nhi",
        );
        assert_eq!(
            grown.unwrap(),
            (
                "{\"changed\":<varies>,\"n\":<1..3>,\"played\":[\"Step\"]}\nclient console:\nhi"
                    .to_owned(),
                vec!["played".to_owned()]
            )
        );
        assert_eq!(news("inp key W", "", "{\"a\":1}").unwrap().0, "{\"a\":1}");
        for open in [
            VARIES,
            "{\"changed\":[<varies>\"closed Hint\"]}",
            "<varies>\nclient console:\nhi",
        ] {
            assert_eq!(news("inp key E", open, "{\"changed\":[],\"n\":2}"), None);
        }
        assert_eq!(news("inp key W", "{\"b\":1}", "{\"a\":1}"), None);
        assert_eq!(news("l --server x", "{\"b\":1}", "{\"a\":1,\"b\":1}"), None);
    }

    #[test]
    fn what_comes_by_chance_with_an_input_is_not_compared() {
        let input = words("inp -p 1 key E");
        let told = |parts: &str| facts(&input, &format!("{{\"changed\":{parts},\"result\":true}}"));
        let calm = told(r#"["opened Shop","me@Coins 40 -> 30"]"#);
        for parts in [
            r#"["opened Shop","me@Coins 40 -> 30","played Sounds.Take2: 0.07, volume 1; +2 more","wrong with the sounds: Sounds.Take2: cut off at volume 1 in its loop; fade it out first (at 0.5 s)"]"#,
            r#"["opened Shop","+6 more","me@Coins 40 -> 30","gone from the world: Workspace.Bed[2]"]"#,
            r#"["opened Shop","me@Coins 40 -> 30","Workspace.Bed[2] health 100 -> 'gone'"]"#,
        ] {
            assert_eq!(told(parts), calm);
        }
        assert_ne!(told(r#"["opened Shop","me@Coins 40 -> 40"]"#), calm);
        assert!(told(r#"["Workspace.Boss health 100 -> 0"]"#).contains("Boss"));
        let nothing = told(r#""nothing on screen or on the player""#);
        assert_eq!(told(r#"["played Sounds.Take1: 0.1, volume 1"]"#), nothing);
        assert_eq!(
            told(r#""nothing but what changes by itself: Main.Timer.Text '9' -> '8'""#),
            nothing
        );
        assert_eq!(
            told(r#"["played Sounds.Take1: 0.1","selected nothing, as before"]"#),
            told(r#""nothing on screen or on the player; selected nothing, as before""#)
        );
        let opened = told(r#"["opened Shop 'Swords'"]"#);
        let broken = compare(&opened, &nothing, &nothing).differences;
        assert_eq!(broken, ["opened Shop 'Swords' -> nothing"]);
        let less = told(r#"["opened Shop 'Swords'","me@Coins 40 -> 30"]"#);
        let broken = compare(&less, &opened, &opened).differences;
        assert_eq!(broken, ["- me@Coins 40 -> 30"]);
        let open = r#"{"changed":[<varies>"closed Hint","played Take1: 0.04, volume 1"],"n":1}"#;
        assert_eq!(
            in_todays_words(&input, open),
            r#"{"changed":[<varies>"closed Hint"],"n":1}"#
        );

        let answer = r#"{"changed":["played Sounds.Take2 and 1 more: 0.07, volume 1; Workspace.Bang: 0.1, volume 1, 3-90 studs away; Workspace.Far: 0.1, volume 1, 75 studs away","gone from the world: Workspace.Bed[2], Workspace.Cat","wrong with the sounds: A.B: cut off at volume 1 in its loop; fade it out first (at 0.5 s); A.C: has no asset to play"]}
[memory] Only 1.2 of 32 GB
[sound] A.D: has no asset to play"#;
        let came = came_with(&input, answer);
        assert_eq!(
            came.names,
            [
                "played Sounds.Take2",
                "played Workspace.Bang",
                "gone from the world: Workspace.Bed[2]",
                "gone from the world: Workspace.Cat",
            ]
        );
        assert!(!came.is_cut && came_with(&input, r#""played A: 0.1; +2 more""#).is_cut);
        assert!(came_with(&words("l --server x"), answer).names.is_empty());
        let faults = sounds(&input, answer);
        assert_eq!(
            faults,
            [
                "[memory] Only 1.2 of 32 GB",
                "[sound] A.D: has no asset to play",
                "[sound] A.B: cut off at volume 1 in its loop; fade it out first (at 0.5 s)",
                "[sound] A.C: has no asset to play",
            ]
        );
        let twice = [faults.clone(), faults].concat();
        assert_eq!(shortened(&twice).len(), 4);
        assert!(shortened(&twice)[3].starts_with("[memory]"));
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
            (
                "l --edit -f a.luau",
                "place not saved\n5\nplace not saved",
                "5",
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
                "{\"actions\":1,\"changed\":[\"nothing\"],\"keysObserved\":{\"W\":true},\"verifiedClicks\":0}",
                "{\"changed\":[\"nothing\"]}",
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
                "{\"clients\":1,\"launchNonce\":\"play-1\",\"ok\":true,\"until\":\"true\",\"untilSeconds\":0.5}\nserver console:\n[error] no\n  at Shop:3\nclient console:\n[print] hi\n[player] Ann died\n[sound] Horn: cut off\n[wait] 60 s and nothing changed yet: x\n[memory] Only 1.2 of 32 GB",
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
