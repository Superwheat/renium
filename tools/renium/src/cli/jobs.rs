//! What people call the jobs Renium's commands do. A command Renium does not
//! know and a question to `rbx docs` are read by the same words: first by what
//! they mean, and a slip of the pen by how it is spelled.
use clap::Command;

use crate::bytecode::edit_distance;

/// A command line and the words that ask for it.
const JOBS: &[(&str, &str)] = &[
    ("rev", "undo rollback revert restore history"),
    ("sx", "close quit exit x"),
    ("play -x", "stop end x"),
    ("play -s", "start"),
    ("so", "open launch"),
    ("rs", "record recording video clip"),
    ("sg", "search grep rg"),
    (
        "sg --requires",
        "refs references requires requirers dependents dependencies usages",
    ),
    (
        "sg --unrequired",
        "unused unreferenced unrequired dead orphans",
    ),
    ("se", "replace substitute edit patch e"),
    ("iu", "upload"),
    ("co", "logs log console output errors warnings"),
    ("tr", "ls list hierarchy"),
    ("f", "query locate lookup"),
    ("sr", "cat read"),
    (
        "sc",
        "screenshot capture cap ca snap snapshot picture photo",
    ),
    ("l", "run ex exec eval e"),
    ("lon", "sync live"),
    ("ps", "sync"),
    ("pl", "sync"),
    ("br", "delete destroy remove"),
    ("rm", "delete destroy remove"),
    ("bs", "set property attribute"),
    ("bg", "property attribute"),
    ("ba", "new insert"),
    ("cp", "duplicate copy"),
    ("mv", "reparent"),
    ("rn", "rename"),
    ("cmp", "diff compare"),
    ("ck", "lint syntax"),
    ("inp", "click tap key keyboard mouse"),
    ("go", "walk jump"),
    ("dev", "phone tablet"),
    ("perf", "profile memory lag"),
    ("publish", "deploy release"),
    ("as", "toolbox marketplace"),
    ("collab", "share"),
    ("upd", "upgrade"),
    ("cfg", "settings"),
    ("docs", "guide manual"),
    ("report", "feedback"),
    ("pi", "import"),
    ("mip", "import"),
    ("bep", "export"),
    ("mep", "export"),
];

/// Words that say nothing about the job.
const PLAIN: &str = "a an the all my of in into to from for on with and or how do can i is as it \
    take make get show go use studio place game file files script scripts source instance \
    instances object objects change changes image images";

/// Words for a job that Roblox's documentation has pages on as well.
const SHARED: &str = "start end run history property attribute click tap key keyboard mouse walk \
    jump phone tablet memory lag profile marketplace share settings new import export compare";

/// The most commands a misspelled name is answered with.
const SHOWN: usize = 4;

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|letter: char| !letter.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
}

fn jobs(word: &str) -> Vec<String> {
    JOBS.iter()
        .filter(|(_, asked)| words(asked).any(|known| known == word))
        .map(|(line, _)| (*line).to_string())
        .collect()
}

/// The command lines `text` asks for, none when a word of it is neither a job,
/// a command nor plain, and whether it asks for nothing Roblox's own
/// documentation could mean: a command's long name, such as `wait`, may.
pub(crate) fn asked(root: &Command, text: &str) -> (Vec<String>, bool) {
    let mut lines = Vec::<String>::new();
    let mut ours = true;
    for word in words(text) {
        if words(PLAIN).any(|plain| plain.eq_ignore_ascii_case(word)) {
            continue;
        }
        let mut meant = jobs(word);
        ours &= !words(SHARED).any(|shared| shared == word);
        if meant.is_empty() {
            let Some(command) = root.find_subcommand(word) else {
                return (Vec::new(), false);
            };
            ours &= word == command.get_name() && word.len() <= 3;
            meant.push(command.get_name().to_string());
        }
        if lines.iter().any(|line| meant.contains(line)) {
            lines.retain(|line| meant.contains(line));
        } else {
            lines.append(&mut meant);
        }
    }
    (lines, ours)
}

/// The command lines whose names, or whose words for a job, are spelled most
/// like `name`.
fn near(parent: &Command, top: bool, name: &str) -> Vec<String> {
    let commands = parent
        .get_subcommands()
        .filter(|command| !command.is_hide_set())
        .flat_map(|command| {
            let line = command.get_name();
            let names = std::iter::once(line).chain(command.get_all_aliases());
            names.map(move |name| (name, line))
        });
    let jobs = JOBS
        .iter()
        .filter(|_| top)
        .flat_map(|(line, asked)| words(asked).map(move |word| (word, *line)));
    let mut found = commands
        .chain(jobs)
        .filter_map(|(known, line)| {
            let begun = name.len() > 2 && known.starts_with(name);
            let distance = if begun { 0 } else { edit_distance(name, known) };
            let other_start = known.chars().next() != name.chars().next();
            (distance <= ((name.len() + 1) / 3).clamp(1, 3) && known.len() > 2)
                .then_some(((distance, other_start), line))
        })
        .collect::<Vec<_>>();
    let nearest = found.iter().map(|(distance, _)| *distance).min();
    found.retain(|(distance, _)| Some(*distance) == nearest);
    let mut lines = Vec::new();
    for (_, line) in found {
        if lines.len() < SHOWN && !lines.iter().any(|known| known == line) {
            lines.push(line.to_string());
        }
    }
    lines
}

/// What a command line does, as its help says: the option's where it has one.
pub(crate) fn about(parent: &Command, line: &str) -> String {
    let mut parts = line.split(" -");
    let command = parts.next().and_then(|name| parent.find_subcommand(name));
    let option = parts.next().and_then(|option| {
        let long = option.strip_prefix('-');
        command?.get_arguments().find(|arg| match long {
            Some(long) => arg.get_long() == Some(long),
            None => arg.get_short() == option.chars().next(),
        })
    });
    let text = match option {
        Some(option) => option.get_help(),
        None => command.and_then(Command::get_about),
    };
    text.map(ToString::to_string).unwrap_or_default()
}

/// The error for a command name Renium does not know.
pub(crate) fn unknown(path: &[String]) -> anyhow::Error {
    let Some((name, parents)) = path.split_last() else {
        return anyhow::anyhow!("Missing command. rbx --help lists commands");
    };
    let root = super::commands();
    let mut parent = &*root;
    for segment in parents {
        parent = parent.find_subcommand(segment).unwrap_or(parent);
    }
    let lower = name.to_ascii_lowercase();
    let mut lines = match parents {
        [] => asked(&root, &lower).0,
        _ => Vec::new(),
    };
    if lines.is_empty() {
        lines = near(parent, parents.is_empty(), &lower);
    }
    let listing = std::iter::once("rbx")
        .chain(parents.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ");
    let mut told = lines
        .iter()
        .map(|line| format!("`{listing} {line}` ({})", about(parent, line)))
        .collect::<Vec<_>>();
    let last = told.pop();
    match (told.is_empty(), last) {
        (true, Some(one)) => anyhow::anyhow!("Unknown command '{name}'. Did you mean {one}?"),
        (false, Some(last)) => anyhow::anyhow!(
            "Unknown command '{name}'. Did you mean {} or {last}?",
            told.join(", ")
        ),
        (_, None) if parents.is_empty() => anyhow::anyhow!(
            "Unknown command '{name}'. `rbx --help` lists the commands, `rbx docs WORDS` finds one by its job and `rbx plugin list` shows those of plugins"
        ),
        (_, None) => {
            anyhow::anyhow!("Unknown command '{name}'. `{listing} --help` lists the commands")
        }
    }
}
