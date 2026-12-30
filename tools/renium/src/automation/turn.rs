//! `rbx turn`: an agent's place in the line for a Studio that several share,
//! and the place that `-w` gives a single command there.
use std::ffi::OsString;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use super::{DaemonFailure, op, presence};
use crate::app::context;
use crate::app::output::{ReportedFailure, print_json_output};
use crate::cli::TurnArgs;
use crate::daemon::daemon_control_request;
use crate::system::tools::{child_command, which};

const ASKS_EVERY: Duration = Duration::from_millis(500);
/// The first in line asks more often, for Studio stands idle until it does.
const FIRST_ASKS_EVERY: Duration = Duration::from_millis(100);
/// How long a new background process may take to serve who waits in line.
const NEW_DAEMON: Duration = Duration::from_secs(30);

fn ask(project: Option<&Path>, parameters: Value) -> Result<Value> {
    daemon_control_request(op::TURN, project, parameters, false)
}

/// Waits in line until it is the turn that `asks` names, for `seconds` at the
/// most.
fn wait_in_line(project: Option<&Path>, mut asks: Value, seconds: Option<f64>) -> Result<Value> {
    let started = Instant::now();
    let mut answered = Instant::now();
    let mut told = Value::Null;
    let mut pause = ASKS_EVERY;
    asks["action"] = json!("ask");
    loop {
        asks["waited"] = json!(started.elapsed().as_secs_f64());
        match ask(project, asks.clone()) {
            Ok(answer) if answer["yours"] == true => return Ok(answer),
            Ok(answer) => {
                answered = Instant::now();
                pause = match answer["before"] == 0 {
                    true => FIRST_ASKS_EVERY,
                    false => ASKS_EVERY,
                };
                let place = json!([answer["before"], answer["for"]]);
                if place != told {
                    eprintln!("{}", answer["told"].as_str().unwrap_or_default());
                    told = place;
                }
            }
            Err(error)
                if told.is_null()
                    || error.is::<DaemonFailure>()
                    || answered.elapsed() > NEW_DAEMON =>
            {
                return Err(error);
            }
            Err(_) => {}
        }
        if let Some(seconds) = seconds.filter(|limit| started.elapsed().as_secs_f64() >= *limit) {
            bail!("It did not become your turn in Studio within {seconds:.0} s");
        }
        thread::sleep(pause);
    }
}

/// The turn that this command has, given back when it is dropped.
pub(crate) struct Held<'a> {
    project: Option<&'a Path>,
    name: String,
}

impl Held<'_> {
    /// Ends the Play that was started in the turn, then the turn.
    fn end(&self) -> Result<Value> {
        let name = json!(self.name);
        let line = ask(self.project, json!({ "action": "show" }))?;
        if line["name"] == name && line["playOf"] == name {
            stop_play(self.project)?;
        }
        ask(self.project, json!({ "action": "end", "name": name }))
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let _ = ask(self.project, json!({ "action": "end", "name": self.name }));
        context::set_turn(None);
    }
}

fn stop_play(project: Option<&Path>) -> Result<()> {
    let stopped = daemon_control_request(op::PLAY_STOP, project, json!({}), false)?;
    ensure!(stopped["ok"] != false, "The Play did not end: {stopped}");
    Ok(())
}

/// Waits for the turn that `asks` names, which this command then belongs to,
/// and ends the Play that a turn before it left.
fn begin(project: Option<&Path>, asks: Value, seconds: Option<f64>) -> Result<Value> {
    let name = asks["name"].as_str().map(str::to_string);
    let answer = wait_in_line(project, asks, seconds)?;
    context::set_turn(name);
    if answer["playLeft"] == true {
        stop_play(project)?;
    }
    Ok(answer)
}

/// Gives a command that asked by `-w` its turn in the same line, and Studio
/// for as long as the answer lives. One of a turn has it already.
pub(crate) fn for_this_command(project: Option<&Path>, seconds: f64) -> Result<Option<Held<'_>>> {
    if !context::turn().is_empty() {
        return Ok(None);
    }
    let started = Instant::now();
    let process = std::process::id();
    let name = format!("#{process}");
    let held = Held { project, name };
    let asks = json!({
        "name": held.name,
        "minutes": 1,
        "why": crate::daemon::command_line(),
        "process": process,
    });
    begin(project, asks, Some(seconds)).context("This did not run")?;
    let left = seconds - started.elapsed().as_secs_f64();
    presence::wait_for_play_to_end(project, left.max(0.0))?;
    Ok(Some(held))
}

/// Runs a command whose `rbx` commands belong to the turn.
pub(crate) fn run(name: &str, command: &[OsString]) -> Result<()> {
    let (program, arguments) = command.split_first().context("Name a command after --")?;
    let named = program.to_str().filter(|name| !name.contains(['/', '\\']));
    let path = match named {
        Some(name) => which(name)?,
        None => program.into(),
    };
    let status = child_command(&path)
        .args(arguments)
        .env("RENIUM_TURN", name)
        .status()
        .with_context(|| format!("Could not run {}", path.display()))?;
    if !status.success() {
        eprintln!("{} ended with {status}", program.display());
        return Err(ReportedFailure.into());
    }
    Ok(())
}

/// Whether a turn with a command says how long that needs.
pub(crate) fn check(args: &TurnArgs) -> Result<()> {
    ensure!(
        args.command.is_empty() || args.minutes.is_some(),
        "Say how many minutes the command needs: rbx turn {} MINUTES WHY -- COMMAND",
        args.name.as_deref().unwrap_or("NAME")
    );
    Ok(())
}

pub(crate) fn command(args: TurnArgs, project: Option<&Path>) -> Result<()> {
    check(&args)?;
    let name = args.name.unwrap_or_else(context::turn);
    if name.is_empty() {
        ensure!(!args.end, "Name the turn to end: rbx turn NAME -x");
        let line = ask(project, json!({ "action": "show" }))?;
        return print_json_output(&line, false);
    }
    let in_a_name = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.');
    ensure!(
        name.chars().all(in_a_name),
        "{name:?} is no name for a turn: take letters, digits, -, _ and . only"
    );
    if args.end {
        let held = Held { project, name };
        context::set_turn(Some(held.name.clone()));
        let ended = held.end();
        std::mem::forget(held);
        return print_json_output(&ended?, false);
    }
    let runs = !args.command.is_empty();
    let asks = json!({
        "name": name,
        "minutes": args.minutes,
        "why": args.why.join(" "),
        "process": runs.then(std::process::id),
    });
    let mut answer = begin(project, asks, args.wait)?;
    if runs {
        let held = Held { project, name };
        let ran = run(&held.name, &args.command);
        let ended = held.end();
        ran?;
        return ended.map(drop);
    }
    if let Some(answer) = answer.as_object_mut() {
        answer.remove("playLeft");
        answer.insert("next".into(), json!(format!("rbx turn {name} -x")));
    }
    print_json_output(&answer, false)
}
