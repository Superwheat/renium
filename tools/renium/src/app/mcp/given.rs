//! The commands of a call: `run`, lines as a shell reads them, or the lists of
//! words that `args` and `steps` hold. In a list a number, a switch or an
//! object stands for its text, and a whole command line for its words;
//! anything else is answered with the form that works.
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use super::{checks, step_subcommand};
use crate::cli::queue::names_a_command;

pub(super) type Command = (Vec<String>, Option<String>);

pub(super) const FORMS: &str =
    "Give run: one command to a line, long text below it as in `l - <<'EOF'`, its lines and EOF";

/// Commands that read their text from stdin where a `-` stands for it.
const TAKE_INPUT: [&str; 5] = ["l", "lc", "ba", "ck", "terrain"];

/// Whether the last word is an option that still needs its value.
fn awaits_value(args: &[String]) -> bool {
    let args = match args {
        [first, rest @ ..] if first == "rbx" => rest,
        args => args,
    };
    let option = args.last().and_then(|word| word.strip_prefix("--"));
    let Some(((_, name), option)) = step_subcommand(args).zip(option) else {
        return false;
    };
    let line = std::iter::once("rbx").chain(args.iter().map(String::as_str));
    let line = line.map(std::ffi::OsString::from).collect::<Vec<_>>();
    let commands = crate::cli::commands_for(&line);
    let mut options = (commands.find_subcommand(name).into_iter())
        .flat_map(|command| command.get_arguments())
        .filter(|arg| arg.get_action().takes_values());
    options.any(|arg| {
        let aliases = arg.get_all_aliases().unwrap_or_default();
        (arg.get_long() == Some(option) || aliases.contains(&option))
            && (arg.get_num_args()).is_none_or(|words| words.min_values() > 0)
    })
}

/// Whether a heredoc of an edit is the next OLD or NEW, not the text of a new
/// script; `after` follows the heredoc's mark.
fn takes_pairs(args: &[String], after: &str) -> bool {
    let after = after.lines().next().unwrap_or_default();
    let mut words = args
        .iter()
        .map(String::as_str)
        .chain(after.split_whitespace());
    step_subcommand(args).is_some_and(|(_, name)| name == "se")
        && !words.any(|word| word == "--new")
}

/// The commands of `text`, each with the text of its heredoc.
fn lines(text: &str) -> Result<Vec<Command>, String> {
    let text = text.replace("\r\n", "\n");
    let mut commands: Vec<Command> = vec![Command::default()];
    let mut heredocs = Vec::<(usize, Option<usize>, String)>::new();
    let mut in_pipe = false;
    // Whether the last word is a bare `-`, which stands for the text below.
    let mut dash = false;
    let mut rest = text.as_str();
    while !rest.is_empty() {
        rest = rest.trim_start_matches([' ', '\t']);
        let at = commands.len() - 1;
        let alone = |mark| {
            let after = rest.strip_prefix(mark)?;
            (after.is_empty() || after.starts_with(char::is_whitespace)).then_some(after)
        };
        let mut ends = true;
        if let Some(after) = rest.strip_prefix('\n') {
            rest = after;
            for (at, value, mark) in heredocs.drain(..) {
                let (input, after) = heredoc(rest, mark)?;
                match value {
                    Some(value) => {
                        let words = &mut commands[at].0;
                        // The NEW for a `-` ends as its OLD does.
                        let is_short = words[value] == "-" && !words[value - 1].ends_with('\n');
                        let whole = input.strip_suffix('\n').filter(|_| is_short);
                        words[value] = whole.unwrap_or(input).to_owned();
                    }
                    None => commands[at].1 = Some(input.to_owned()),
                }
                rest = after;
                // The next text of the same command may begin beside the mark.
                ends = !rest.trim_start_matches([' ', '\t']).starts_with("<<");
            }
        } else if let Some(after) = alone("&&").or_else(|| alone(";")) {
            rest = after;
        } else if commands[at].0.is_empty() && rest.starts_with('#') || alone("#").is_some() {
            rest = &rest[rest.find('\n').unwrap_or(rest.len())..];
            ends = false;
        } else if let Some(after) = rest.strip_prefix("<<") {
            let (mark, after) = checks::next_word(after.strip_prefix('-').unwrap_or(after))?;
            let args = &mut commands[at].0;
            let value = (awaits_value(args) || takes_pairs(args, after)).then(|| {
                if dash {
                    args.pop();
                    args.pop_if(|word| matches!(word.as_str(), "-f" | "--file"));
                }
                args.push(if dash { "-" } else { "" }.to_owned());
                args.len() - 1
            });
            let mark = mark.ok_or("<< needs the word that ends its text")?;
            heredocs.push((at, value, mark));
            rest = after;
            ends = false;
            dash = false;
        } else {
            let line = rest.lines().next().unwrap_or_default();
            let (word, after) = checks::next_word(rest)
                .map_err(|wrong| format!("{wrong}, from `{}` on", checks::cut(line, 60)))?;
            let typed = &rest[..rest.len() - after.len()];
            ends = typed.ends_with(';') && !typed.ends_with("\\;");
            in_pipe |= typed == "|"
                && matches!(
                    checks::next_word(after)?.0.as_deref(),
                    Some("head" | "tail")
                );
            let mut word = word.filter(|_| !in_pipe && !matches!(typed, "2>&1" | "2>/dev/null"));
            if let Some(word) = word.as_mut().filter(|_| ends) {
                word.pop();
            }
            commands[at].0.extend(word);
            dash = typed == "-";
            rest = after;
        }
        if ends {
            commands.push(Command::default());
            in_pipe = false;
        }
    }
    if let Some((.., mark)) = heredocs.first() {
        heredoc(rest, mark)?;
    }
    for (args, input) in &mut commands {
        if args.first().is_some_and(|word| word == "rbx") {
            args.remove(0);
        }
        let named = step_subcommand(args).is_some_and(|(_, name)| TAKE_INPUT.contains(&name));
        if named && input.is_some() && !args.iter().any(|word| word == "-" || word == "--batch") {
            args.push("-".into());
        }
    }
    commands.retain(|(args, _)| !args.is_empty());
    Ok(commands)
}

/// The text up to the line that is `mark` alone, or `mark` with the start of
/// another text beside it, and what follows.
fn heredoc(text: &str, mark: impl AsRef<str>) -> Result<(&str, &str), String> {
    let mark = mark.as_ref();
    let mut end = 0;
    for line in text.split_inclusive('\n') {
        if line.trim() == mark {
            return Ok((&text[..end], &text[end + line.len()..]));
        }
        let beside = line.trim_start().strip_prefix(mark);
        if let Some(next) = beside.filter(|next| next.trim_start().starts_with("<<")) {
            return Ok((&text[..end], &text[end + line.len() - next.len()..]));
        }
        end += line.len();
    }
    Err(format!(
        "the text of <<{mark} has no line {mark} at its end"
    ))
}

fn text(given: &Value) -> Option<String> {
    match given {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

pub(super) fn optional_text<'de, D: Deserializer<'de>>(
    from: D,
) -> Result<Option<String>, D::Error> {
    Value::deserialize(from).map(|given| text(&given))
}

fn words(given: &Value) -> Result<Vec<String>, String> {
    let list = match given {
        Value::Array(list) => list.as_slice(),
        line => std::slice::from_ref(line),
    };
    let word = |word: &Value| {
        text(word)
            .filter(|_| !word.is_array())
            .ok_or_else(|| format!("{word} is not a word of a command"))
    };
    let mut words = list.iter().map(word).collect::<Result<Vec<_>, _>>()?;
    // No command has a space in its name, so this one is a line of words.
    if let Some(line) = words.first()
        && line.contains(char::is_whitespace)
        && !line.starts_with('-')
    {
        let Ok([(args, None)]) = <[Command; 1]>::try_from(lines(line)?) else {
            return Err(format!("{line:?} is not one command"));
        };
        words.splice(..1, args);
    }
    if words.first().is_some_and(|word| word == "rbx") {
        words.remove(0);
    }
    if words.first().is_none_or(|word| word.trim().is_empty()) {
        return Err("no command is given".into());
    }
    Ok(words)
}

fn command(step: &Value) -> Result<Command, String> {
    let Value::Object(step) = step else {
        let words = words(step)?;
        return if step.is_array() || names_a_command(&words) {
            Ok((words, None))
        } else {
            Err(format!("{step} is not a command"))
        };
    };
    if let Some(key) = step.keys().find(|key| *key != "args" && *key != "stdin") {
        return Err(format!("a step takes args and stdin, not {key}"));
    }
    let args = step.get("args").ok_or("args is missing")?;
    Ok((words(args)?, step.get("stdin").and_then(text)))
}

/// What to send instead of a failed line that was written for a shell. The
/// words of an edit or of typed keys are text, whatever they look like.
pub(super) fn shell_line(args: &[String]) -> Option<String> {
    let joins = |word: &String| matches!(word.as_str(), "&&" | "||" | ";" | "&");
    let shell = |word: &String| matches!(word.as_str(), "|" | ">" | ">>" | "2>&1") || joins(word);
    let at = args.iter().position(shell)?;
    if matches!(step_subcommand(args), Some((_, "se" | "me" | "inp" | "sp"))) {
        return None;
    }
    let commands = args.split(joins).map(|line| match line {
        [first, rest @ ..] if first == "rbx" => rest,
        line => line,
    });
    let commands = commands.collect::<Vec<_>>();
    if commands.len() > 1 && commands.iter().all(|line| names_a_command(line)) {
        let lines = commands.iter().map(|line| {
            let words = line.iter().map(|word| checks::quoted(word));
            words.collect::<Vec<_>>().join(" ")
        });
        let run = lines.collect::<Vec<_>>().join("\n");
        return Some(format!(
            "That is no single command. Send {}",
            serde_json::json!({ "run": run })
        ));
    }
    let extra = args[at..].join(" ");
    Some(format!(
        "That is no single command. Leave out `{extra}`; --limit N shortens a list"
    ))
}

pub(super) fn commands(
    run: Option<&Value>,
    args: Option<&Value>,
    steps: Option<&Value>,
) -> Result<Vec<Command>, String> {
    let told = |wrong| format!("{wrong}. {FORMS}");
    match (run.or(steps), args) {
        (None, None) => Ok(Vec::new()),
        _ if run.is_some() && steps.is_some() => Err(FORMS.into()),
        (Some(Value::String(text)), None) | (None, Some(Value::String(text))) => {
            lines(text).map_err(told)
        }
        (None, Some(args)) => words(args).map(|args| vec![(args, None)]).map_err(told),
        (Some(Value::Array(steps)), None) => {
            let numbered = steps.iter().enumerate().map(|(index, step)| {
                command(step).map_err(|wrong| told(format!("step {}: {wrong}", index + 1)))
            });
            numbered.collect()
        }
        _ => Err(FORMS.into()),
    }
}

#[test]
fn clear_input_is_taken_and_unclear_input_answered_with_its_form() {
    use serde_json::json;

    let read = |given: Value| commands(given.get("run"), given.get("args"), given.get("steps"));
    let shown = |commands: Vec<Command>| {
        let shown = commands.into_iter().map(|(args, stdin)| {
            args.join("|") + &stdin.map_or(String::new(), |stdin| format!(" < {stdin}"))
        });
        shown.collect::<Vec<_>>().join("; ")
    };
    for (given, expected) in [
        (
            json!({"args": ["tr", "Lobby", "--depth", 3]}),
            "tr|Lobby|--depth|3",
        ),
        (json!({"args": ["sg CashEvent -c"]}), "sg|CashEvent|-c"),
        (json!({"args": "rbx sg 'Cash Event'"}), "sg|Cash Event"),
        (json!({"args": ["rbx", "co"]}), "co"),
        (
            json!({"args": ["l --server", "return 1 + 1"]}),
            "l|--server|return 1 + 1",
        ),
        (
            json!({"args": ["--place=My Place", "co"]}),
            "--place=My Place|co",
        ),
        (
            json!({"steps": ["sg A -c", ["tr", "B", 2], {"args": ["ba", "--batch", {"ops": []}]}]}),
            "sg|A|-c; tr|B|2; ba|--batch|{\"ops\":[]}",
        ),
        (
            json!({"steps": [{"args": "ba --batch -", "stdin": {"ops": []}}, "co"]}),
            "ba|--batch|- < {\"ops\":[]}; co",
        ),
        (json!({"steps": []}), ""),
        (
            json!({"run": "rbx sg CashEvent -c\n\n# the shop\nlc 'return \"a\\n\"' # once\nplay -x"}),
            "sg|CashEvent|-c; lc|return \"a\\n\"; play|-x",
        ),
        (
            json!({"run": "ps && play -s; co 2>&1 | tail -5\nbs A -p CFrame=1,2,3;0,90,0 -p 'Text=a && b;'"}),
            "ps; play|-s; co; bs|A|-p|CFrame=1,2,3;0,90,0|-p|Text=a && b;",
        ),
        (
            json!({"run": "se A.luau --new <<'EOF'\r\nprint(\"it's\")\n\n  -- <<X\r\nEOF\r\nl --server <<-X && ba - <<\"Y Z\"\n1\n  X\nPad Part\nY Z\nps"}),
            "se|A.luau|--new < print(\"it's\")\n\n  -- <<X\n; l|--server|- < 1\n; ba|- < Pad Part\n; ps",
        ),
        (
            json!({"run": "rbx test --push A --server <<'EOF' --shot\nlocal a = 1\nreturn a\nEOF\nbs A -p <<B\nx\nB"}),
            "test|--push|A|--server|local a = 1\nreturn a\n|--shot; bs|A|-p < x\n",
        ),
        (
            json!({"run": "l --server \"return `\\`{me.Name}\\`, \\$ \\n`\" 'a\n  b'"}),
            "l|--server|return ``{me.Name}`, $ \\n`|a\n  b",
        ),
        (
            json!({"run": "se A <<'EOF'\n\ta\nEOF <<'EOF'\n\tb\n\tc\nEOF\nps\nse B --all <<'OLD' <<'NEW'\na\nOLD\nNEW\nco"}),
            "se|A|\ta\n|\tb\n\tc\n; ps; se|B|--all|a\n|; co",
        ),
        (
            json!({"run": "se A 'old' - <<'EOF'\nnew\nEOF\nse A $'old\\n' - <<X\nnew\nX\nse A -f - <<X\na\nX\nse A - <<X\na\nX\nse A + '-' <<X\na\nX"}),
            "se|A|old|new; se|A|old\n|new\n; se|A|a; se|A|a; se|A|+|-|a\n",
        ),
        (
            json!({"run": "se A <<EOF --new\na\nEOF\nse A $'a\\n\\tb' $'it\\'s \\\\ \\d' \"$'\""}),
            "se|A|--new < a\n; se|A|a\n\tb|it's \\ \\d|$'",
        ),
        (json!({"run": [["co"], "ps"]}), "co; ps"),
        (json!({"steps": "sg A\nco"}), "sg|A; co"),
    ] {
        assert_eq!(
            read(given.clone()).map(shown).as_deref(),
            Ok(expected),
            "{given}"
        );
    }
    for (line, told) in [
        ("sg Cash | head -5", "Leave out `| head -5`; --limit N"),
        ("sr A:1-2 2>&1", "Leave out `2>&1`"),
        (
            "sr A:1-2 && rbx sg A -c ; co",
            r#"Send {"run":"sr A:1-2\nsg A -c\nco"}"#,
        ),
        ("sr A && echo done", "Leave out `&& echo done`"),
        ("se A && and", ""),
        ("bs A -p B=1", ""),
    ] {
        let line = line.split(' ').map(str::to_owned).collect::<Vec<_>>();
        let answer = shell_line(&line).unwrap_or_default();
        assert_eq!(answer.is_empty(), told.is_empty(), "{line:?}: {answer}");
        assert!(answer.contains(told), "{line:?}: {answer}");
    }
    for (given, wrong) in [
        (
            json!({"steps": ["sg", "CashEvent", "-c"]}),
            "step 2: \"CashEvent\" is not a command. ",
        ),
        (
            json!({"steps": [["co"], ["tr", ["A"]]]}),
            "step 2: [\"A\"] is not a word",
        ),
        (
            json!({"steps": [["co"], {"args": ["ck", "-"], "input": "x"}]}),
            "step 2: a step takes args",
        ),
        (
            json!({"steps": [{"stdin": "x"}]}),
            "step 1: args is missing",
        ),
        (json!({"steps": [["co"], []]}), "step 2: no command"),
        (json!({"args": [""]}), "no command"),
        (json!({"steps": [null]}), "step 1: null is not a word"),
        (json!({"steps": 3}), "Give run"),
        (json!({"args": ["co"], "steps": [["co"]]}), "Give run"),
        (json!({"run": "co", "steps": [["co"]]}), "Give run"),
        (
            json!({"run": "ps\nlc 'return 1\nps"}),
            "a ' is never closed, from `'return 1` on. ",
        ),
        (
            json!({"run": "l - <<'EOF'\nreturn 1\nps"}),
            "the text of <<EOF has no line EOF at its end. ",
        ),
        (json!({"run": "l - <<EOF"}), "the text of <<EOF has no"),
        (
            json!({"args": ["sg A\nsg B"]}),
            "\"sg A\\nsg B\" is not one command",
        ),
        (json!({"args": ["sg 'A"]}), "a ' is never closed"),
    ] {
        let error = read(given.clone()).unwrap_err();
        assert!(
            error.starts_with(wrong) && error.ends_with(FORMS),
            "{given}: {error}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::queue::{asks_for_help, read};

    /// The commands a guide shows, each with the number of its line and
    /// whether it is one of a code block, not one that a sentence names. A
    /// sentence may leave out the `rbx`.
    fn examples(guide: &str) -> Vec<(usize, String, bool)> {
        let is_command = |text: &&str| {
            let Some((name, _)) = text.split_once(' ') else {
                return false;
            };
            let line = ["rbx", name].map(std::ffi::OsString::from);
            let commands = crate::cli::commands_for(&line);
            // Wally is also a program of its own.
            name == "rbx" || name != "wally" && commands.find_subcommand(name).is_some()
        };
        let mut found = Vec::new();
        let mut in_block = false;
        for (at, line) in guide.lines().enumerate() {
            if line.trim_start().starts_with("```") {
                in_block = !in_block;
            } else if in_block {
                let line = line.trim();
                let command = line.starts_with("rbx ").then(|| line.to_string());
                found.extend(command.map(|command| (at + 1, command, true)));
            } else {
                let quoted = line.split('`').skip(1).step_by(2);
                let commands = quoted.filter(is_command);
                found.extend(commands.map(|text| (at + 1, text.to_string(), false)));
            }
        }
        found
    }

    /// Why Renium does not take a command, with a value for each `PLACE_ID`.
    fn refusal(args: &[String]) -> Option<String> {
        let refused = |args: &[String]| read(args).err().filter(|error| !asks_for_help(error));
        let error = refused(args)?;
        let is_name = |word: &str| word.bytes().all(|byte| matches!(byte, b'A'..=b'Z' | b'_'));
        let filled = args.iter().map(|word| match word.as_str() {
            "METHOD" => "get".to_string(),
            "CATEGORY" => "games".to_string(),
            name if is_name(name) => "1".to_string(),
            word => word.replace("ARGUMENTS", "1"),
        });
        refused(&filled.collect::<Vec<_>>())?;
        Some(format!("{error:#}"))
    }

    #[test]
    fn every_command_in_the_guides_is_one_renium_takes() {
        let mut refused = Vec::new();
        for (guide, text) in crate::project::workflows::guide_texts() {
            for (line, command, in_block) in examples(text) {
                let whole = match command.contains("<<'EOF'") {
                    true => format!("{command}\nx\nEOF"),
                    false => command.clone(),
                };
                let wrong = match lines(&whole) {
                    Err(wrong) => Some(wrong),
                    Ok(commands) => commands.iter().find_map(|(args, _)| refusal(args)),
                };
                // A sentence may name a command or an option alone.
                let is_part = |wrong: &String| {
                    let of_command = wrong.starts_with("Add ") || wrong.contains("also needs one");
                    !in_block && (of_command || wrong.ends_with("needs a value"))
                };
                let wrong = wrong.filter(|wrong| !is_part(wrong));
                refused.extend(wrong.map(|wrong| format!("{guide}:{line} `{command}`: {wrong}")));
            }
        }
        assert!(refused.is_empty(), "{}", refused.join("\n"));
    }
}
