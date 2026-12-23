//! The commands of a call, read from the JSON a client sent. A number, a
//! switch or an object stands for its text, and a whole command line for its
//! words; anything else is answered with the form that works.
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use super::{checks, step_subcommand};
use crate::cli::queue::names_a_command;

pub(super) type Command = (Vec<String>, Option<String>);

pub(super) const FORMS: &str = r#"Give args for one command, {"args":["sg","TEXT"]}, or steps for several, {"steps":[["sg","TEXT"],{"args":["l","-"],"stdin":"CODE"}]}"#;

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
        let mut lines = checks::read_steps(line)?.steps;
        if lines.len() != 1 {
            return Err(format!("{line:?} is not one command"));
        }
        words.splice(..1, lines.remove(0).args);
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
    if matches!(step_subcommand(args), Some((_, "se" | "me" | "inp"))) {
        return None;
    }
    let commands = args.split(joins).map(|line| match line {
        [first, rest @ ..] if first == "rbx" => rest,
        line => line,
    });
    let commands = commands.collect::<Vec<_>>();
    if commands.len() > 1 && commands.iter().all(|line| names_a_command(line)) {
        let steps = serde_json::json!({ "steps": commands });
        return Some(format!(
            "args is one command, not a shell line. Send {steps}"
        ));
    }
    let extra = args[at..].join(" ");
    Some(format!(
        "args is one command, not a shell line. Leave out `{extra}`; --limit N shortens a list"
    ))
}

pub(super) fn commands(
    args: Option<&Value>,
    steps: Option<&Value>,
) -> Result<Vec<Command>, String> {
    match (args, steps) {
        (None, None) => Ok(Vec::new()),
        (Some(args), None) => words(args)
            .map(|args| vec![(args, None)])
            .map_err(|wrong| format!("args: {wrong}. {FORMS}")),
        (None, Some(Value::Array(steps))) => {
            let numbered = steps.iter().enumerate().map(|(index, step)| {
                command(step).map_err(|wrong| format!("step {}: {wrong}. {FORMS}", index + 1))
            });
            numbered.collect()
        }
        _ => Err(FORMS.into()),
    }
}

#[test]
fn clear_input_is_taken_and_unclear_input_answered_with_its_form() {
    use serde_json::json;

    let read = |given: Value| commands(given.get("args"), given.get("steps"));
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
            r#"Send {"steps":[["sr","A:1-2"],["sg","A","-c"],["co"]]}"#,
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
        (json!({"args": [""]}), "args: no command"),
        (json!({"steps": [null]}), "step 1: null is not a word"),
        (json!({"steps": "sg A"}), "Give args for"),
        (json!({"args": ["co"], "steps": [["co"]]}), "Give args for"),
        (
            json!({"args": ["sg A\nsg B"]}),
            "args: \"sg A\\nsg B\" is not one command",
        ),
        (json!({"args": ["sg 'A"]}), "args: a ' is never closed"),
    ] {
        let error = read(given.clone()).unwrap_err();
        assert!(
            error.starts_with(wrong) && error.contains("{\"steps\":[["),
            "{given}: {error}"
        );
    }
}
