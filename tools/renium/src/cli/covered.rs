//! Every command and option is used by a test or a scenario row: one that is not
//! could stop working without anybody noticing.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use clap::{Arg, Command};

use crate::tests::support::source_dir;

/// The texts in quotes that stand beside each other in brackets, and each text
/// that is a command line by itself.
fn lines_in(text: &str, found: &mut Vec<Vec<String>>) {
    let mut open: Vec<Vec<String>> = Vec::new();
    let mut rest = text.chars().peekable();
    let mut before = ' ';
    while let Some(c) = rest.next() {
        match c {
            '(' | '[' | '{' => open.push(Vec::new()),
            ')' | ']' | '}' => found.extend(open.pop().filter(|line| !line.is_empty())),
            '/' if rest.peek() == Some(&'/') && before != ':' => {
                while rest.next_if(|c| *c != '\n').is_some() {}
            }
            '\'' if before == 'b' || rest.clone().nth(1) == Some('\'') => {
                rest.nth(1);
            }
            '"' | '`' => {
                let mut word = String::new();
                while let Some(one) = rest.next().filter(|one| *one != c) {
                    match one {
                        '\\' => match rest.next() {
                            Some('n') => word.push('\n'),
                            other => word.extend(other),
                        },
                        one => word.push(one),
                    }
                }
                if word.contains(' ') {
                    found.extend(
                        (word.lines())
                            .map(|line| line.split_whitespace().map(str::to_owned).collect()),
                    );
                }
                if let Some(line) = open.last_mut() {
                    line.push(word);
                }
            }
            _ => {}
        }
        before = c;
    }
}

fn names(command: &Command) -> Vec<&str> {
    std::iter::once(command.get_name())
        .chain(command.get_all_aliases())
        .collect()
}

fn says(arg: &Arg, word: &str) -> bool {
    if let Some(long) = word.strip_prefix("--") {
        let long = long.split('=').next();
        return arg.get_long() == long
            || (arg.get_all_aliases().unwrap_or_default().iter()).any(|one| Some(*one) == long);
    }
    let Some(shorts) = word.strip_prefix('-') else {
        return false;
    };
    arg.get_short().is_some_and(|short| {
        shorts.starts_with(short)
            || (shorts.len() < 4
                && shorts.chars().all(char::is_alphabetic)
                && shorts.contains(short))
    })
}

/// An option that several commands describe in the same words is one: they take
/// it from each other.
fn option_of(arg: &Arg) -> String {
    let help = arg.get_help().map(ToString::to_string);
    format!("{} {}", arg.get_id(), help.unwrap_or_default())
}

fn mark(command: &Command, name: &str, line: &[String], used: &mut BTreeSet<String>) {
    used.insert(name.to_owned());
    for (at, word) in line.iter().enumerate() {
        if let Some(below) = (command.get_subcommands()).find(|one| names(one).contains(&&**word)) {
            let name = format!("{name} {}", below.get_name());
            mark(below, &name, &line[at + 1..], used);
            // What holds for all of them may stand behind one.
            let rest = line[at + 1..].iter();
            let of_all = command.get_arguments().filter(|arg| arg.is_global_set());
            let of_all = of_all.filter(|arg| rest.clone().any(|word| says(arg, word)));
            used.extend(of_all.map(option_of));
            return;
        }
        for arg in command.get_arguments().filter(|arg| says(arg, word)) {
            used.insert(option_of(arg));
        }
    }
}

/// What `used` lacks of a command, as it is typed.
fn missing(command: &Command, name: &str, used: &mut BTreeSet<String>, found: &mut Vec<String>) {
    let mut options = Vec::new();
    for arg in command.get_arguments().filter(|arg| !arg.is_hide_set()) {
        let long = arg.get_long().map(|long| format!("--{long}"));
        let short = arg.get_short().map(|short| format!("-{short}"));
        if let Some(option) = long.or(short)
            && used.insert(option_of(arg))
        {
            options.push(option);
        }
    }
    if !used.contains(name) || !options.is_empty() {
        let itself = if used.contains(name) { "" } else { " itself" };
        found.push(format!("{name}{itself} {}", options.join(" ")));
    }
    for below in command.get_subcommands().filter(|one| !one.is_hide_set()) {
        missing(below, &format!("{name} {}", below.get_name()), used, found);
    }
}

/// The tests below a folder, each one a text.
fn read(folder: &Path, kind: &str, tests: &mut Vec<String>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            read(&path, kind, tests);
        } else if path.extension().is_some_and(|one| one == kind) && !path.ends_with("covered.rs") {
            let text = fs::read_to_string(&path).unwrap();
            let whole = kind != "rs"
                || (path.components()).any(|part| part.as_os_str() == "tests")
                || path.to_string_lossy().contains("_tests");
            let from = if whole { Some(0) } else { text.find("#[test]") };
            if let Some(from) = from {
                let begins = if kind == "py" { "\ndef " } else { "\n#[test]" };
                tests.extend(
                    text[from..]
                        .replace('\r', "")
                        .split(begins)
                        .map(str::to_owned),
                );
            }
        }
    }
}

#[test]
fn every_command_and_option_is_used_by_a_test() {
    let root = source_dir();
    let mut tests = Vec::new();
    read(&root.join("src"), "rs", &mut tests);
    read(&root.join("tests"), "rs", &mut tests);
    read(&root.join("tests"), "mjs", &mut tests);
    read(&root.join("scenarios/areas"), "py", &mut tests);
    let asked = include_str!("../tests/offline/requests.txt").lines();
    for line in asked.filter(|line| !line.starts_with(' ')) {
        tests.push(format!("{line:?}"));
    }
    let commands = crate::cli::command();
    let mut used = BTreeSet::new();
    for test in &tests {
        let mut lines = Vec::new();
        lines_in(test, &mut lines);
        let mut named = Vec::new();
        let mut without = Vec::new();
        for line in &lines {
            // What stands before a command is the program or an option of all commands.
            let begins = line.iter().take(3).enumerate().find_map(|(at, word)| {
                let mut commands = commands.get_subcommands();
                Some((at, commands.find(|one| names(one).contains(&&**word))?))
            });
            let starts =
                |(at, _): &(usize, _)| *at == 0 || line[0] == "rbx" || line[0].starts_with('-');
            if let Some((at, command)) = begins.filter(starts) {
                mark(command, command.get_name(), &line[at + 1..], &mut used);
                named.push(command);
            } else if line.iter().any(|word| word.starts_with('-')) {
                without.push(line);
            }
        }
        // A test that runs one command often gives its name in one place.
        for line in without {
            for command in &named {
                mark(command, command.get_name(), line, &mut used);
            }
        }
    }
    let mut found = Vec::new();
    for command in commands.get_subcommands().filter(|one| !one.is_hide_set()) {
        missing(command, command.get_name(), &mut used, &mut found);
    }
    assert!(found.is_empty(), "used by no test:\n{}", found.join("\n"));
}

/// An option that a run without Studio has no use for is refused: whoever gives
/// one takes the answer for one with it.
#[test]
fn an_offline_test_takes_no_option_it_leaves_out() {
    let commands = crate::cli::command();
    let test = commands.find_subcommand("test").unwrap();
    let offline = (test.get_arguments())
        .find(|one| one.get_id() == "offline")
        .unwrap();
    let refused = test.get_arg_conflicts_with(offline);
    let taken = (test.get_arguments())
        .filter(|one| !one.is_hide_set() && !refused.contains(one))
        .map(|one| one.get_id().as_str())
        .collect::<Vec<_>>();
    assert_eq!(taken, ["offline", "with"]);
}

#[test]
fn every_command_has_an_example() {
    let commands = crate::cli::command();
    let mut without = Vec::new();
    for command in commands.get_subcommands().filter(|one| !one.is_hide_set()) {
        let name = command.get_name();
        let help = command.get_after_help().map(ToString::to_string);
        let help = help.unwrap_or_default();
        if !help.contains(&format!("rbx {name}")) {
            without.push(name);
        }
    }
    assert!(without.is_empty(), "without an example: {without:?}");
}

#[test]
fn the_examples_of_the_help_name_nothing_of_how_renium_works() {
    fn walk(command: &clap::Command, seen: &mut usize) {
        if let Some(examples) = command.get_after_help() {
            let examples = examples.to_string();
            *seen += examples.matches("rbx ").count();
            for inner in ["--bridge", "--control-port", "--daemon "] {
                assert!(!examples.contains(inner), "{}: {inner}", command.get_name());
            }
        }
        command.get_subcommands().for_each(|one| walk(one, seen));
    }
    let mut seen = 0;
    (super::command().get_subcommands()).for_each(|one| walk(one, &mut seen));
    assert!(seen > 100, "{seen} examples");
}
