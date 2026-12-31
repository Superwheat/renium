//! Command lines read as they were meant. A word a command does not know may
//! name one of its options, a place in its line or another command by a
//! common name; it is taken for that one. What is still refused is refused in
//! one line that says what the command takes.
use std::ffi::OsString;
use std::ops::DerefMut;
use std::path::Path;

use anyhow::Result;
use clap::error::{ContextKind, ErrorKind};
use clap::{Arg, ArgAction, ArgMatches, Command};

use super::queue::{StepKind, usual_kind};
use crate::app::report::without_secrets;
use crate::bytecode::{assign::is_assignment, edit_distance};
use crate::cloud::command::{JOBS, no_option};
use crate::roblox::services::{DEFAULT_SYNC_SERVICES, without_game};

/// Names Renium's commands use for one thing, the first a command has being
/// the one it means, and the words that stand for it elsewhere.
const SAME: &[(&[&str], &[&str])] = &[
    (
        &["limit"],
        &["tail", "last", "lines", "head", "max", "num", "count"],
    ),
    (
        &["grep", "query", "query-or-service"],
        &[
            "search", "filter", "query", "text", "pattern", "match", "contains",
        ],
    ),
    (&["output"], &["out", "save", "shot"]),
    (
        &["in", "path"],
        &[
            "in", "under", "inside", "within", "folder", "dir", "file", "path",
        ],
    ),
    (
        &["timeout", "until-timeout", "max-seconds"],
        &["timeout", "seconds", "duration"],
    ),
    (&["depth"], &["max-depth", "maxdepth", "levels"]),
    (&["class-name"], &["type"]),
    (&["property"], &["prop", "props", "properties", "set"]),
    (&["attribute"], &["attr", "attrs", "attributes"]),
    (&["target"], &["path"]),
    (&["list"], &["ls"]),
    (&["condition"], &["until"]),
    (&["stop"], &["off", "end", "close"]),
];

/// A word that makes one command's line another command's.
const ELSEWHERE: &[(&str, &str, &str)] = &[
    ("play", "status", "status"),
    ("lon", "status", "lst"),
    ("lon", "stop", "lof"),
    ("lon", "off", "lof"),
    ("lof", "status", "lst"),
    ("rs", "stop", "re"),
    ("re", "start", "rs"),
    ("ps", "dry-run", "cmp studio"),
    ("ps", "check", "cmp studio"),
    ("sc", "device", "dev set --shot"),
    ("in", "where", "f"),
    ("tr", "where", "f"),
];

/// An option of a command that others of it stand for.
const TOGETHER: &[(&str, &str, &[&str])] = &[
    ("wait", "--client-until", &["--client"]),
    ("cmp", "--scripts-only", &["--class", "LuaSourceContainer"]),
];

/// Parses a command line by the commands `commands_for` gives for it and gives
/// it as it was meant, or refuses it in one line. A call for help or the
/// version, and a line without a word, come back as clap's own error, which
/// prints the help.
pub(crate) fn parse<T: DerefMut<Target = Command>>(
    commands_for: impl Fn(&[OsString]) -> T,
    mut arguments: Vec<OsString>,
) -> Result<(ArgMatches, Vec<OsString>)> {
    // A shell that reads a list with Windows line ends leaves one on each name.
    for word in &mut arguments {
        if let Some(bare) = word.to_str().and_then(|word| word.strip_suffix('\r')) {
            *word = bare.into();
        }
    }
    let arguments = own_sourcemap(&commands_for, arguments);
    let root = commands_for(&arguments);
    let mut arguments = Line::new(&root, arguments).with_long_options(&root);
    drop(root);
    loop {
        let mut root = commands_for(&arguments);
        let error = match root.try_get_matches_from_mut(&arguments) {
            Ok(matches) => {
                let Some((typed, line)) = other_name(&root, &matches) else {
                    if !searches_a_place(&matches) {
                        return Ok((matches, arguments));
                    }
                    let line = Line::new(&root, arguments);
                    let at = line.command_at;
                    arguments = line.arguments;
                    arguments[at] = "q".into();
                    continue;
                };
                if let Some(at) = arguments.iter().position(|word| **word == *typed) {
                    arguments.splice(at..=at, line.split(' ').map(OsString::from));
                }
                continue;
            }
            Err(error) if error.use_stderr() && arguments.len() > 1 => error,
            Err(help) => return Err(help.into()),
        };
        let line = Line::new(&root, arguments);
        match line.respelled(&error) {
            Some(again) => arguments = again,
            None => anyhow::bail!(line.refusal(&error)),
        }
    }
}

/// `sourcemap` is Rojo's word, and `sm` where a line of it says nothing that
/// only Rojo's takes.
fn own_sourcemap<T: DerefMut<Target = Command>>(
    commands_for: impl Fn(&[OsString]) -> T,
    arguments: Vec<OsString>,
) -> Vec<OsString> {
    let Some(at) = arguments.iter().position(|word| word == "sourcemap") else {
        return arguments;
    };
    let mut own = arguments.clone();
    own[at] = "sm".into();
    let matches = commands_for(&own).try_get_matches_from_mut(&own);
    let is_own = matches.is_ok_and(|matches| matches.subcommand_name() == Some("sm"));
    match is_own && !super::rojo::called_as_rojo() {
        true => own,
        false => arguments,
    }
}

/// The command line an unknown name stands for, where it stands for one alone,
/// that one only reads or looks, and no plugin goes by the name.
fn other_name(root: &Command, matches: &ArgMatches) -> Option<(String, String)> {
    let typed = matches.subcommand_name()?;
    if root.find_subcommand(typed).is_some() || crate::plugins::is_installed(typed) {
        return None;
    }
    let [line] = <[String; 1]>::try_from(super::jobs::asked(&super::command(), typed).0).ok()?;
    let kind = usual_kind(line.split(' ').next()?);
    (kind.reads() || kind == StepKind::Look).then(|| (typed.to_owned(), line))
}

/// Whether it is `f Place.rbxl QUERY`, which `q` answers.
fn searches_a_place(matches: &ArgMatches) -> bool {
    let Some(("f", asked)) = matches.subcommand() else {
        return false;
    };
    let first = asked.try_get_one::<String>("query_or_service");
    let first = first.ok().flatten();
    first.is_some_and(|first| crate::studio::target::names_place_file(first))
}

struct Line<'a> {
    root: &'a Command,
    arguments: Vec<OsString>,
    command: &'a Command,
    /// The names of the command as typed, up to the last one.
    names: String,
    command_at: usize,
}

fn named(error: &clap::Error, kind: ContextKind) -> String {
    error.get(kind).map(ToString::to_string).unwrap_or_default()
}

/// What an option takes whose value could not be read as a number.
fn number_meant(error: &clap::Error) -> Option<&'static str> {
    match std::error::Error::source(error)?.to_string().as_str() {
        "invalid digit found in string" => Some("a whole number"),
        "invalid float literal" => Some("a number"),
        _ => None,
    }
}

fn is_called(arg: &Arg, name: &str) -> bool {
    match arg.get_long() {
        Some(long) => long == name,
        None => {
            let id = arg.get_id().as_str().replace('_', "-");
            arg.is_positional() && (id == name || id.strip_suffix('s') == Some(name))
        }
    }
}

/// Whether a word of a line is this option, by its long, short or other name.
pub(crate) fn is_typed(arg: &Arg, word: &str) -> bool {
    let long = word.strip_prefix("--");
    arg.get_short()
        .is_some_and(|short| *word == *format!("-{short}"))
        || long.is_some_and(|long| {
            arg.get_long() == Some(long)
                || arg.get_all_aliases().is_some_and(|all| all.contains(&long))
        })
}

fn takes_value(arg: &Arg) -> bool {
    arg.is_positional() || arg.get_action().takes_values()
}

/// Whether `word` is an option whose value is the next word.
fn takes_next<'a>(mut arguments: impl Iterator<Item = &'a Arg>, word: &str) -> bool {
    let option = arguments.find(|arg| is_typed(arg, word));
    option.is_some_and(takes_value)
}

fn words_for(word: &str) -> impl Iterator<Item = &str> {
    let same = SAME.iter().filter(move |(_, words)| words.contains(&word));
    std::iter::once(word).chain(same.flat_map(|(names, _)| names.iter().copied()))
}

impl<'a> Line<'a> {
    fn new(root: &'a Command, arguments: Vec<OsString>) -> Self {
        let mut command = root;
        let program = arguments.first().map(Path::new).and_then(Path::file_stem);
        let mut names = match program.map(|name| name.to_string_lossy()) {
            Some(name) if name != "renium" => name.into_owned(),
            _ => "rbx".into(),
        };
        let mut command_at = 0;
        let mut at = 1;
        while let Some(word) = arguments.get(at).map(|word| word.to_string_lossy()) {
            if let Some(child) = command.find_subcommand(&*word) {
                command = child;
                command_at = at;
                names = format!("{names} {word}");
            } else if word.starts_with('-') {
                let mut arguments = root.get_arguments().chain(command.get_arguments());
                let long = format!("-{word}");
                let known = arguments.find(|arg| is_typed(arg, &word) || is_typed(arg, &long));
                at += usize::from(known.is_some_and(takes_value));
            } else {
                break;
            }
            at += 1;
        }
        Self {
            root,
            arguments,
            command,
            names,
            command_at,
        }
    }

    /// The line with the second dash of a long option typed with one (`f -name
    /// Shop`), which would be read as short ones (`-n ame`). A command that
    /// takes several words of text keeps them as they are.
    fn with_long_options(mut self, root: &Command) -> Vec<OsString> {
        let takes = || self.command.get_arguments().chain(root.get_arguments());
        let text = takes().filter(|arg| arg.is_positional() && arg.is_allow_hyphen_values_set());
        let texts = text.map(|arg| arg.get_num_args().map_or(1, |words| words.max_values()));
        let texts = texts.fold(0, usize::saturating_add);
        if texts > 1 {
            return self.arguments;
        }
        let is_switch =
            |letter: char| takes().any(|arg| arg.get_short() == Some(letter) && !takes_value(arg));
        let is_depth = |arg: &Arg| arg.get_long() == Some("depth");
        let mut long = Vec::new();
        let mut levels = Vec::new();
        let mut at = 1;
        while let Some(word) = self.arguments.get(at).and_then(|word| word.to_str()) {
            // `-A2`, which clap reads as the text a command takes.
            if let Some((option, number)) = word.split_at_checked(2)
                && texts == 1
                && !number.is_empty()
                && number.bytes().all(|byte| byte.is_ascii_digit())
                && takes_next(takes(), option)
            {
                let apart = [option.into(), number.into()];
                self.arguments.splice(at..=at, apart);
                at += 2;
                continue;
            }
            let name = word.strip_prefix('-').unwrap_or_default();
            let name = name.split('=').next().unwrap_or_default();
            let called = |name| {
                let typed = format!("--{name}");
                takes().find(|arg| is_typed(arg, &typed) || is_called(arg, name))
            };
            let mut letters = name.chars().rev().skip(1).peekable();
            let is_word = letters.peek().is_some() && !letters.all(is_switch);
            if word == "--" || self.command_at == 0 && !word.starts_with('-') {
                break;
            } else if word == "-d" && self.is_number(at + 1) && takes().any(is_depth) {
                levels.push(at);
                at += 1;
            } else if !is_word || name.starts_with('-') {
                at += usize::from(takes_next(takes(), word));
            } else if let Some(arg) = words_for(name).find_map(called) {
                long.push(at);
                at += usize::from(takes_value(arg) && !word.contains('='));
            }
            at += 1;
        }
        for at in long {
            let mut word = OsString::from("-");
            word.push(&self.arguments[at]);
            self.arguments[at] = word;
        }
        // `-d` is the source folder, and a number after it the depth.
        for at in levels {
            self.arguments[at] = "--depth".into();
        }
        self.arguments
    }

    fn is_number(&self, at: usize) -> bool {
        let word = self.arguments.get(at).and_then(|word| word.to_str());
        word.is_some_and(|word| word.parse::<usize>().is_ok())
    }

    fn respelled(&self, error: &clap::Error) -> Option<Vec<OsString>> {
        let mut again = self.arguments.clone();
        if error.kind() == ErrorKind::InvalidSubcommand {
            let word = named(error, ContextKind::InvalidSubcommand);
            let at = again.iter().position(|argument| *argument == *word)?;
            let mut jobs = JOBS.iter().filter(|_| self.command.get_name() == "oc");
            let name = words_for(&word).find(|n| self.command.find_subcommand(n).is_some());
            let meant = match jobs.find(|(words, _)| words.contains(&word.as_str())) {
                Some((_, meant)) => *meant,
                None => &[name?],
            };
            again.splice(at..=at, meant.iter().map(OsString::from));
            return Some(again);
        }
        // `ba -` reads its edits as `ba --batch -` does.
        let reads_edits = |arg: &Arg| arg.get_long() == Some("batch");
        if let Some(at) = again.iter().position(|word| word == "-")
            && again[at - 1] != "--batch"
            && self.command.get_arguments().any(reads_edits)
        {
            again.insert(at, "--batch".into());
            return Some(again);
        }
        if let Some(at) = self.value_alone() {
            again.insert(at, "--property".into());
            return Some(again);
        }
        if let Some(again) = self.new_instance() {
            return Some(again);
        }
        // Without code to read it around, `lc --server CODE` means the server's own run.
        if error.kind() == ErrorKind::MissingRequiredArgument
            && self.command.get_name() == "lc"
            && again.iter().any(|argument| argument == "--server")
        {
            again[self.command_at] = "l".into();
            return Some(again);
        }
        // A number that may be left out was, before the next word (`--around a.png`).
        let value = named(error, ContextKind::InvalidValue);
        let at = again.iter().position(|argument| *argument == *value);
        if let Some(at) = at.filter(|_| number_meant(error).is_some())
            && let Some(option) = again[at - 1].to_str()
            && self.command.get_arguments().any(|arg| {
                let values = arg.get_num_args();
                is_typed(arg, option) && values.is_some_and(|values| values.min_values() == 0)
            })
        {
            let option = again.remove(at - 1);
            again.push(option);
            return Some(again);
        }
        // `-l` is the limit here and lists the files alone in grep.
        let counts = |arg: &Arg| arg.get_long() == Some("count") && !takes_value(arg);
        if let Some(at) = again.iter().position(|word| word == "-l")
            && !self.is_number(at + 1)
            && self.command.get_arguments().any(counts)
        {
            again[at] = "--count".into();
            return Some(again);
        }
        if error.kind() != ErrorKind::UnknownArgument {
            return None;
        }
        let together = TOGETHER.iter().find_map(|(command, word, others)| {
            let at = again.iter().position(|argument| *argument == **word)?;
            (self.command.get_name() == *command).then_some((at, others))
        });
        if let Some((at, others)) = together {
            again.splice(at..=at, others.iter().map(OsString::from));
            return Some(again);
        }
        let elsewhere = ELSEWHERE.iter().find_map(|(command, word, other)| {
            let mut words = again.iter().skip(self.command_at + 1);
            let at = words.position(|argument| {
                argument.to_str().map(|a| a.trim_start_matches('-')) == Some(*word)
            })?;
            (self.command.get_name() == *command).then_some((self.command_at + 1 + at, other))
        });
        if let Some((at, other)) = elsewhere {
            // `f` takes `--where` as well, beside the path to search below.
            if again[at] != "--where" {
                again.remove(at);
            }
            let other = other.split(' ').map(OsString::from);
            again.splice(self.command_at..=self.command_at, other);
            return Some(again);
        }
        let unknown = named(error, ContextKind::InvalidArg);
        // A place on the far side of the origin (`go -300,60`) is no option.
        let point = again.iter_mut().find(|word| {
            let word = word.to_string_lossy();
            word.starts_with(&unknown)
                && word.contains(',')
                && word
                    .split(',')
                    .all(|axis| axis.trim().parse::<f64>().is_ok())
        });
        if let Some(point) = point {
            *point = format!(" {}", point.to_string_lossy()).into();
            return Some(again);
        }
        let at = again.iter().position(|argument| {
            let argument = argument.to_string_lossy();
            let rest = argument.strip_prefix(&unknown);
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('='))
        })?;
        if self.command_at == 0 || at < self.command_at {
            return self.behind_its_command(again, at);
        }
        // A question may name an option (`docs play --saves copy`).
        if self.command.get_name() == "docs" {
            again.insert(at, "--".into());
            return Some(again);
        }
        let Some(word) = unknown.strip_prefix("--") else {
            if let Some(option) = self.taken_for_a_value(at) {
                again.remove(option);
                return Some(again);
            }
            return self.placed(again, at);
        };
        if word == "json" {
            again[at] = "--output-mode=json".into();
            return Some(again);
        }
        // `se` pushes unless told not to; the others push only with `--push`.
        let pushes = |arg: &Arg| arg.get_long() == Some("push");
        if word == "no-push" && self.command.get_arguments().any(pushes) {
            again.remove(at);
            return Some(again);
        }
        let counts = |arg: &Arg| arg.get_long() == Some("count-by");
        if again[at] == "--count"
            && !self.is_number(at + 1)
            && self.command.get_arguments().any(counts)
        {
            again[at] = "--count-by=className".into();
            return Some(again);
        }
        let arg = words_for(word).find_map(|name| {
            let mut arguments = self.command.get_arguments();
            arguments.find(|arg| is_called(arg, name) && takes_value(arg))
        })?;
        let typed = again[at].to_string_lossy().into_owned();
        let value = typed.split_once('=').map(|(_, value)| value);
        match (arg.get_long(), value) {
            (Some(long), Some(value)) => again[at] = format!("--{long}={value}").into(),
            (Some(long), None) => again[at] = format!("--{long}").into(),
            (None, Some(value)) => again[at] = value.into(),
            (None, None) => drop(again.remove(at)),
        }
        Some(again)
    }

    /// An option typed before its command (`-w 30 l CODE`): the command, the
    /// first word that names one with such an option, moves in front of it.
    fn behind_its_command(&self, mut again: Vec<OsString>, at: usize) -> Option<Vec<OsString>> {
        let option = again[at].to_str()?.split('=').next()?;
        let words = again.iter().enumerate().skip(at + 1);
        let mut commands =
            words.filter_map(|(at, word)| Some((at, self.root.find_subcommand(word)?)));
        let has_it = |(_, command): &(usize, &Command)| {
            command.get_arguments().any(|arg| is_typed(arg, option))
        };
        let (command_at, _) = commands.clone().find(has_it).or_else(|| commands.next())?;
        let command = again.remove(command_at);
        again.insert(at, command);
        Some(again)
    }

    /// The option right before the refused word `at` that a place in the line
    /// took for its value: it stands for that place (`wait --until EXPR`).
    fn taken_for_a_value(&self, at: usize) -> Option<usize> {
        let option = at.checked_sub(1).filter(|at| *at > self.command_at)?;
        let word = self.arguments[option].to_str()?.strip_prefix("--")?;
        let is_place = |name| {
            let mut arguments = self.command.get_arguments();
            arguments.any(|arg| arg.is_positional() && is_called(arg, name))
        };
        words_for(word).any(is_place).then_some(option)
    }

    /// An option the command does not have, which its place for a text took, so
    /// that the word behind it had no place left (`l --play CODE`).
    fn taken_for_a_text(&self) -> Option<String> {
        let takes = || {
            self.command
                .get_arguments()
                .chain(self.root.get_arguments())
        };
        let mut at = self.command_at + 1;
        while let Some(word) = self.arguments.get(at) {
            let word = word.to_string_lossy();
            let is_name = |name: &str| {
                name.starts_with(|first: char| first.is_ascii_alphabetic())
                    && (name.chars()).all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
            };
            let is_option = match word.strip_prefix("--") {
                Some(name) => is_name(name),
                None => word.len() == 2 && word.strip_prefix('-').is_some_and(is_name),
            };
            if is_option && !takes().any(|arg| is_typed(arg, &word)) {
                return Some(word.into_owned());
            }
            at += 1 + usize::from(takes_next(takes(), &word));
        }
        None
    }

    /// Where a `NAME=VALUE` stands without its option in the line of a
    /// command that sets properties (`bs Lighting Brightness=3`).
    fn value_alone(&self) -> Option<usize> {
        let mut arguments = self.command.get_arguments();
        arguments.find(|arg| {
            arg.get_long() == Some("property") && matches!(arg.get_action(), ArgAction::Append)
        })?;
        (self.command_at + 1..self.arguments.len()).find(|&at| {
            let before = self.arguments[at - 1].to_string_lossy();
            is_assignment(&self.arguments[at].to_string_lossy()) && !before.starts_with('-')
        })
    }

    /// The words of a command line that are neither an option nor its value.
    fn bare_words(&self) -> Vec<usize> {
        let mut bare = Vec::new();
        let mut at = self.command_at + 1;
        while let Some(word) = self.arguments.get(at) {
            let word = word.to_string_lossy();
            if !word.starts_with('-') || *word == *"-" {
                bare.push(at);
            }
            at += 1 + usize::from(takes_next(self.command.get_arguments(), &word));
        }
        bare
    }

    /// A new instance written as its path and its class (`ba Workspace
    /// Map.Door Part`), for the command that takes a name, a class and a
    /// parent as options.
    fn new_instance(&self) -> Option<Vec<OsString>> {
        let long = |name: &str| {
            let mut arguments = self.command.get_arguments();
            arguments.any(|arg| arg.get_long() == Some(name))
        };
        let typed = |short: &str, long: &str| {
            (self.arguments.iter().map(|word| word.to_string_lossy()))
                .any(|word| word.starts_with(short) || word.starts_with(long))
        };
        if !(long("name") && long("class-name") && long("no-parent")) || typed("-n", "--name") {
            return None;
        }
        let bare = self.bare_words();
        let words = bare
            .iter()
            .map(|at| self.arguments[*at].to_str())
            .collect::<Option<Vec<_>>>()?;
        let (class, path) = match typed("-c", "--class") {
            true => (None, &words[..]),
            false => {
                let (class, path) = words.split_last()?;
                rbx_reflection_database::get().ok()?.classes.get(*class)?;
                (Some(*class), path)
            }
        };
        let path = match (class, path) {
            (_, [service, parent, name]) => format!("{service}.{parent}.{name}"),
            (None, _) => return None,
            (_, [path]) => path.to_string(),
            (_, [service, path]) if path.starts_with(&format!("{service}.")) => path.to_string(),
            (_, [service, path]) => format!("{service}.{path}"),
            _ => return None,
        };
        let path = without_game(&path);
        let (parent, name) = path.rsplit_once('.')?;
        let mut again = self.arguments[..=self.command_at].to_vec();
        again.extend([parent, "--name", name].map(OsString::from));
        again.extend(
            class
                .iter()
                .flat_map(|class| ["--class-name", class].map(OsString::from)),
        );
        let rest = self.arguments.iter().enumerate().skip(self.command_at + 1);
        again.extend(
            rest.filter(|(at, _)| !bare.contains(at))
                .map(|(_, word)| word.clone()),
        );
        Some(again)
    }

    /// A word on its own that is one of the command's switches (`play stop`),
    /// a service it takes by option (`pl Workspace`) or the file it writes
    /// (`build Game.rbxl`).
    fn placed(&self, mut again: Vec<OsString>, at: usize) -> Option<Vec<OsString>> {
        let word = again[at].to_str()?.to_owned();
        if DEFAULT_SYNC_SERVICES.contains(&word.as_str()) {
            let mut arguments = self.command.get_arguments();
            arguments.find(|arg| arg.get_long() == Some("services"))?;
            again.insert(at, "--services".into());
            return Some(again);
        }
        let mut arguments = self.command.get_arguments();
        if Path::new(&word).extension().is_some()
            && !word.starts_with('-')
            && arguments.any(|arg| arg.get_long() == Some("output"))
            && !again
                .iter()
                .any(|argument| argument == "--output" || argument == "-o")
        {
            again.insert(at, "--output".into());
            return Some(again);
        }
        let switch = words_for(&word).find(|word| {
            let mut switches = self.command.get_arguments();
            switches.any(|arg| arg.get_long() == Some(*word) && !takes_value(arg))
        })?;
        again[at] = format!("--{switch}").into();
        Some(again)
    }

    fn refusal(&self, error: &clap::Error) -> String {
        let names = &self.names;
        let bare = |kind| named(error, kind).replace(['<', '>', '[', ']'], "");
        let unknown = bare(ContextKind::InvalidArg);
        let other = bare(ContextKind::PriorArg);
        match error.kind() {
            ErrorKind::UnknownArgument if self.command_at == 0 => format!(
                "`{names}` has no {0}; options stand behind a command, as in `{names} COMMAND {0}`, and `{names} help` lists the commands",
                short(&unknown)
            ),
            ErrorKind::UnknownArgument => self.cloud_operation(&unknown).unwrap_or_else(|| {
                let option = match unknown.starts_with('-') {
                    true => None,
                    false => self.taken_for_a_text(),
                };
                let option = option.unwrap_or(unknown);
                let told = match self.nearest(&option) {
                    _ if option == "--shot" => {
                        "a picture is a line of its own: `rbx sc -p 1`".to_string()
                    }
                    Some(near) => format!("did you mean --{near}?"),
                    None => format!("it takes {}", self.takes()),
                };
                format!("`{names}` has no {}; {told}", short(&option))
            }),
            ErrorKind::InvalidSubcommand => {
                let word = named(error, ContextKind::InvalidSubcommand);
                let commands = self.command.get_subcommands();
                let shown = commands.filter(|command| !command.is_hide_set());
                let told = match nearest(&word, shown.map(|command| command.get_name())) {
                    Some(near) => format!("did you mean `{names} {near}`?"),
                    None if super::command().find_subcommand(&word).is_some() => {
                        format!("`rbx {word}` is a command of its own")
                    }
                    None => format!("it takes {}", self.takes()),
                };
                format!("`{names}` has no {word}; {told}")
            }
            ErrorKind::MissingSubcommand | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
                format!("`{names}` also needs one of {}", self.takes())
            }
            ErrorKind::MissingRequiredArgument => format!(
                "Add {unknown} to `{names}{}`",
                without_secrets(
                    self.arguments[self.command_at + 1..]
                        .iter()
                        .map(|argument| argument.to_string_lossy().into_owned())
                )
                .iter()
                .map(|argument| format!(" {}", short(argument)))
                .collect::<String>()
            ),
            ErrorKind::ArgumentConflict if unknown == other || other.is_empty() => {
                format!("{unknown} is given twice; give it once")
            }
            ErrorKind::ArgumentConflict => {
                let option = |usage: &str| match usage.starts_with('-') {
                    true => usage.split(' ').next().unwrap_or_default().to_string(),
                    false => usage.to_string(),
                };
                let (one, other) = (option(&unknown), option(&other));
                format!("{one} and {other} exclude each other; leave one out")
            }
            ErrorKind::InvalidValue if error.get(ContextKind::ValidValue).is_some() => {
                let value = named(error, ContextKind::InvalidValue);
                let valid = named(error, ContextKind::ValidValue);
                match value.is_empty() {
                    true if valid.is_empty() => format!("{unknown} needs a value"),
                    true => format!("{unknown} needs a value: {valid}"),
                    false => format!("{unknown} takes {valid}, not {value}"),
                }
            }
            ErrorKind::ValueValidation if let Some(number) = number_meant(error) => {
                let value = named(error, ContextKind::InvalidValue);
                format!("{unknown} takes {number}, not {}", short(&value))
            }
            _ => {
                let text = error.to_string();
                let first = text.lines().next().unwrap_or_default();
                first.trim_start_matches("error: ").to_owned()
            }
        }
    }

    /// The refusal of an option by the `oc` operation it was typed for, whose
    /// options are fewer than those of its category.
    fn cloud_operation(&self, option: &str) -> Option<String> {
        self.names.split(' ').find(|name| *name == "oc")?;
        let action = self.bare_words().first().map(|at| &self.arguments[*at]);
        let action = action.and_then(|action| action.to_str());
        no_option(self.command.get_name(), action, option)
    }

    /// The option that a misspelled one stands for.
    fn nearest(&self, typed: &str) -> Option<&str> {
        let typed = typed.strip_prefix("--")?;
        let shown = self
            .command
            .get_arguments()
            .filter(|arg| !arg.is_hide_set());
        nearest(typed, shown.filter_map(Arg::get_long))
    }

    fn takes(&self) -> String {
        let commands = self.command.get_subcommands();
        let commands = commands.filter(|command| !command.is_hide_set());
        let words = commands.map(|command| command.get_name().to_owned());
        let words = words.collect::<Vec<_>>();
        if !words.is_empty() {
            return words.join(", ");
        }
        let arguments = self.command.get_arguments();
        let arguments = arguments.filter(|arg| {
            let shared = matches!(arg.get_id().as_str(), "help" | "wait_seconds" | "ports");
            !arg.is_hide_set() && !shared
        });
        // Paths as JSON are what programs give.
        let arguments = arguments.map(|arg| arg.to_string().replace(['<', '>'], ""));
        let mut arguments = arguments
            .filter(|argument| !argument.ends_with("_JSON"))
            .collect::<Vec<_>>();
        arguments.dedup();
        match arguments.is_empty() {
            true => "no arguments".into(),
            false => arguments.join(", "),
        }
    }
}

/// The one of `names` that a misspelled one stands for.
fn nearest<'a>(typed: &str, names: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let (distance, name) = names.map(|name| (edit_distance(typed, name), name)).min()?;
    (distance * 3 <= typed.len()).then_some(name)
}

/// An argument as a refusal repeats it: quoted where the shell needs it, and
/// only the start of a long one.
fn short(argument: &str) -> String {
    const SHOWN: usize = 60;
    let line = argument.lines().next().unwrap_or_default();
    let cut = line
        .char_indices()
        .nth(SHOWN)
        .map_or(line.len(), |(at, _)| at);
    let more = if cut < argument.len() { "…" } else { "" };
    match line.contains(' ') || line.is_empty() {
        true => format!("'{}{more}'", &line[..cut]),
        false => format!("{}{more}", &line[..cut]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(line: &[&str]) -> Result<Vec<String>> {
        let arguments = std::iter::once(&"rbx").chain(line).map(OsString::from);
        let (_, meant) = parse(crate::cli::commands_for, arguments.collect())?;
        let meant = meant[1..].iter();
        Ok(meant
            .map(|word| word.to_string_lossy().into_owned())
            .collect())
    }

    #[test]
    fn a_word_with_one_meaning_is_taken_for_it() {
        for (typed, meant) in [
            (
                &["co", "--search", "shopw"][..],
                &["co", "--grep", "shopw"][..],
            ),
            (&["co", "--tail", "20"], &["co", "--limit", "20"]),
            (&["ck", "Shop.luau\r"], &["ck", "Shop.luau"]),
            (
                &["go", "-300,60", "Shop.Door", "-4,-5.5,6", "-p1"],
                &["go", " -300,60", "Shop.Door", " -4,-5.5,6", "-p1"],
            ),
            (
                &["co", "--last=30", "-p", "1"],
                &["co", "--limit=30", "-p", "1"],
            ),
            (&["sc", "--shot", "a.png"], &["sc", "--output", "a.png"]),
            (
                &["sc", "--look-at", "Shop", "--around", "a.png"],
                &["sc", "--look-at", "Shop", "a.png", "--around"],
            ),
            (
                &["lc", "--server", "return 1", "-p", "1"],
                &["l", "--server", "return 1", "-p", "1"],
            ),
            (
                &["ui", "-p", "1", "--path", "Shop", "--depth", "2"],
                &["ui", "-p", "1", "Shop", "--depth", "2"],
            ),
            (
                &["sg", "Door", "--folder", "src"],
                &["sg", "Door", "--in", "src"],
            ),
            (
                &["sg", "--folder", "src", "->"],
                &["sg", "--in", "src", "->"],
            ),
            (
                &["sg", "-rnE", "-e", "--name", "src"],
                &["sg", "-rnE", "-e", "--name", "src"],
            ),
            (&["sg", "--!strict", "-c"], &["sg", "--!strict", "-c"]),
            (
                &["sg", "-l", "Fire", "src"],
                &["sg", "--count", "Fire", "src"],
            ),
            (
                &["sg", "-A2", "-e", "-B2", "-C3"],
                &["sg", "-A", "2", "-e", "-B2", "-C", "3"],
            ),
            (&["f", "-name", "Shop"], &["f", "--name", "Shop"]),
            (
                &["tr", "Workspace", "-depth", "2", "-limit=9"],
                &["tr", "Workspace", "--depth", "2", "--limit=9"],
            ),
            (
                &["tr", "Workspace", "-d", "1"],
                &["tr", "Workspace", "--depth", "1"],
            ),
            (
                &["tr", "Workspace", "-d", "src"],
                &["tr", "Workspace", "-d", "src"],
            ),
            (
                &["f", "is:Part", "--count"],
                &["f", "is:Part", "--count-by=className"],
            ),
            (
                &["q", "a.rbxl", "is:Part", "--count", "5"],
                &["q", "a.rbxl", "is:Part", "--limit", "5"],
            ),
            (
                &["bs", "Lobby", "-props", "A=1", "--set", "B=2"],
                &["bs", "Lobby", "--property", "A=1", "--property", "B=2"],
            ),
            (
                &["bs", "Lobby", "--no-push", "A=1"],
                &["bs", "Lobby", "--property", "A=1"],
            ),
            (
                &["-place", "Shop", "f", "Door", "-yes"],
                &["--place", "Shop", "f", "Door", "--yes"],
            ),
            (&["my-plugin", "-place", "x"], &["my-plugin", "-place", "x"]),
            (
                &["bs", "Lighting", "-push", "-p", "Name=-push"],
                &["bs", "Lighting", "--push", "-p", "Name=-push"],
            ),
            (
                &["sg", "-in", "-e", "-count"],
                &["sg", "-in", "-e", "-count"],
            ),
            (
                &["se", "A.luau", "-all", "-new"],
                &["se", "A.luau", "-all", "-new"],
            ),
            (&["ss", "-- TODO"], &["ss", "-- TODO"]),
            (
                &["f", "Door", "--under", "Maps"],
                &["f", "Door", "--path", "Maps"],
            ),
            (&["f", "--query=Door"], &["f", "Door"]),
            (&["sr", "--target", "Shop"], &["sr", "Shop"]),
            (
                &["wait", "-t", "3", "--until", "Data.Get(me)"],
                &["wait", "-t", "3", "Data.Get(me)"],
            ),
            (
                &["wait", "--client-until", "Main.Shop", "-t", "3"],
                &["wait", "--client", "Main.Shop", "-t", "3"],
            ),
            (
                &["cmp", "studio", "--scripts-only"],
                &["cmp", "studio", "--class", "LuaSourceContainer"],
            ),
            (
                &["rf", "--file", "a.mp4", "--frames", "1"],
                &["rf", "a.mp4", "--frames", "1"],
            ),
            (&["ba", "-", "--push"], &["ba", "--batch", "-", "--push"]),
            (
                &[
                    "sc",
                    "--preview",
                    "StarterGui.Shop",
                    "--device",
                    "iPhone SE",
                ],
                &[
                    "dev",
                    "set",
                    "--shot",
                    "--preview",
                    "StarterGui.Shop",
                    "iPhone SE",
                ],
            ),
            (&["play", "start"], &["play", "--start"]),
            (&["play", "stop"], &["play", "--stop"]),
            (&["play", "off"], &["play", "--stop"]),
            (&["ps", "--dry-run", "a.luau"], &["cmp", "studio", "a.luau"]),
            (&["play", "--status"], &["status"]),
            (
                &["--place", "play", "play", "status"],
                &["--place", "play", "status"],
            ),
            (&["rs", "stop"], &["re"]),
            (
                &["in", "Workspace.Map", "--where", "is:Part", "-F", "props"],
                &["f", "Workspace.Map", "--where", "is:Part", "-F", "props"],
            ),
            (
                &["tr", "Workspace", "Map.Shop", "--where", "is:Light"],
                &["f", "Workspace", "Map.Shop", "--where", "is:Light"],
            ),
            (
                &["f", "Place.rbxl", "Lighting", "-l", "5"],
                &["q", "Place.rbxl", "Lighting", "-l", "5"],
            ),
            (
                &["--place", "f", "find", "Place.rbxlx", "is:Light"],
                &["--place", "f", "q", "Place.rbxlx", "is:Light"],
            ),
            (&["lon", "--stop"], &["lof"]),
            (&["lon", "off"], &["lof"]),
            (&["dm", "ls"], &["dm", "list"]),
            (
                &["-w", "30", "l", "return 3"],
                &["l", "-w", "30", "return 3"],
            ),
            (
                &["--place", "Shop", "-p", "1", "-n", "5", "co"],
                &["--place", "Shop", "co", "-p", "1", "-n", "5"],
            ),
            (&["--limit=3", "co"], &["co", "--limit=3"]),
            (&["-s", "play"], &["play", "-s"]),
            (&["oc", "bans"], &["oc", "restriction"]),
            (&["oc", "logs", "5"], &["oc", "server", "logs", "5"]),
            (
                &["oc", "--universe", "5", "ban", "1", "Cheating"],
                &[
                    "oc",
                    "--universe",
                    "5",
                    "restriction",
                    "ban",
                    "1",
                    "Cheating",
                ],
            ),
            (
                &["oc", "message", "news", "hi"],
                &["oc", "universe", "message", "news", "hi"],
            ),
            (
                &["oc", "versions", "-l", "5"],
                &["oc", "place", "history", "-l", "5"],
            ),
            (&["grep", "Door", "-n"], &["sg", "Door", "-n"]),
            (&["refs", "Shop"], &["sg", "--requires", "Shop"]),
            // Only what reads or looks is taken for the command it means.
            (&["undo"], &["undo"]),
            (&["close"], &["close"]),
            (&["pl", "Workspace"], &["pl", "--services", "Workspace"]),
            (&["lst", "--json"], &["lst", "--output-mode=json"]),
            (
                &["bs", "Lighting", "Brightness=3"],
                &["bs", "Lighting", "--property", "Brightness=3"],
            ),
            (
                &[
                    "ba",
                    "ReplicatedStorage",
                    "Remotes.Buy",
                    "RemoteEvent",
                    "--push",
                ],
                &[
                    "ba",
                    "ReplicatedStorage.Remotes",
                    "--name",
                    "Buy",
                    "--class-name",
                    "RemoteEvent",
                    "--push",
                ],
            ),
            (
                &["ba", "Workspace", "Lobby", "Door", "-c", "Part"],
                &["ba", "Workspace.Lobby", "--name", "Door", "-c", "Part"],
            ),
            (
                &["ba", "Workspace.Door", "Part", "-p", "Anchored=true"],
                &[
                    "ba",
                    "Workspace",
                    "--name",
                    "Door",
                    "--class-name",
                    "Part",
                    "-p",
                    "Anchored=true",
                ],
            ),
        ] {
            match read(typed) {
                Ok(read) => assert_eq!(read, meant, "{typed:?}"),
                Err(error) => panic!("{typed:?}: {error}"),
            }
        }
    }

    #[test]
    fn a_refusal_is_one_line_with_what_the_command_takes() {
        for (typed, told) in [
            (
                &["co", "--detail"][..],
                "`rbx co` has no --detail; it takes --limit LIMIT, ",
            ),
            (&["pl", "Lobby"], "`rbx pl` has no Lobby; it takes "),
            (
                &["lc", "-p", "1", "return 1", "--shot"],
                "`rbx lc` has no --shot; a picture is a line of its own: `rbx sc -p 1`",
            ),
            (
                &["in", "Lobby", "--offline"],
                "--name NAME, --class-name CLASS_NAME, [TARGET]..., --project-root PATH, ",
            ),
            (
                &["wait", "-t", "3", "--edit", "workspace.Door"],
                "`rbx wait` has no --edit; it takes ",
            ),
            (&["l", "-- x", "Door"], "`rbx l` has no Door; it takes "),
            (
                &["bs", "Lobby", "Brightness", "3"],
                "Add --property NAME=VALUE to `rbx bs Lobby Brightness 3`",
            ),
            (&["--nope", "play"], "`rbx play` has no --nope; it takes "),
            (&["-w", "30"], "`rbx` has no -w; options stand behind a "),
            (
                &["sg", "--nope", "Door"],
                "`rbx sg` has no --nope; it takes [QUERY], ",
            ),
            (&["sg", "-rnz", "Door"], "`rbx sg` has no -rnz; "),
            (
                &["ss", "--nope=1", "Door"],
                "`rbx ss` has no --nope; it takes KEYWORD, ",
            ),
            (&["sc", "--path", "Main.Shop"], "`rbx sc` has no --path; "),
            (
                &["dm", "begin"],
                "`rbx dm` has no begin; it takes list, status, ",
            ),
            (
                &["oc", "publish"],
                "`rbx oc` has no publish; `rbx publish` is a command of its own",
            ),
            (
                &["oc", "dat", "stores"],
                "`rbx oc` has no dat; did you mean `rbx oc data`?",
            ),
            (
                &["oc", "--universe", "5", "ban", "1", "x", "--dry-run"],
                "`rbx oc restriction ban USER REASON` has no --dry-run; it takes --field ",
            ),
            (
                &["oc", "--key", "a", "games", "--all"],
                "`rbx oc games` has no --all; it takes [NAME]",
            ),
            (&["sr", "--outline"], "Add TARGET... to `rbx sr --outline`"),
            (
                &["upload", "a.rbxl", "--cookie", "secret"],
                "Add --asset-id ID to `rbx upload a.rbxl --cookie [redacted]`",
            ),
            (&["sg", "a", "-o", "-c"], "exclude each other"),
            (
                &["sc", "--frames-ms", "0,90", "--annotate", "Shop"],
                "--frames-ms and --annotate exclude each other; ",
            ),
            (&["co", "--level", "loud"], "--level LEVEL takes "),
            (&["wait", "''"], "an empty text is always true; "),
            (
                &["play", "--leave", "-p", "both"],
                "with --leave the player: 2 or Player2",
            ),
            (&["rv", "maybe"], "DECISION takes apply, skip, not maybe"),
            (
                &["tr", "Workspace", "--depth", "x"],
                "--depth DEPTH takes a whole number, not x",
            ),
            (
                &["wait", "X", "-t", "soon"],
                "--timeout TIMEOUT takes a number, not soon",
            ),
            (
                &["co", "--limt", "9"],
                "has no --limt; did you mean --limit?",
            ),
        ] {
            let error = read(typed).unwrap_err().to_string();
            assert!(error.contains(told), "{typed:?}: {error}");
            assert!(
                !error.contains('\n') && error.len() < 700,
                "{typed:?}: {error}"
            );
        }
        let alone = read(&[]).unwrap_err().to_string();
        assert!(alone.contains("New here?") && alone.contains("Create a Renium project here"));
    }
}
