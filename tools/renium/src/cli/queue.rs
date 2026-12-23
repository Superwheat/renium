//! What a queue asks about a step's command line: whether it can run at all,
//! and what it leaves behind for the steps after it.
use std::ffi::OsString;

use anyhow::Result;

use super::{Commands, StartStopPlayArgs};
use crate::automation::{commands, script_edit};
use crate::studio::automation::{check_luau, check_play, check_wait};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum StepKind {
    Read,
    Look,
    Session,
    PlayEnd,
    Change,
}

fn typed(args: &[String]) -> Vec<OsString> {
    let words = args.iter().map(String::as_str);
    std::iter::once("rbx")
        .chain(words)
        .map(OsString::from)
        .collect()
}

fn parse(args: &[String]) -> Result<(super::Cli, clap::ArgMatches)> {
    let (arguments, _) = crate::rewrite_leading_root_args(typed(args))?;
    crate::read_arguments(&mut super::commands(), arguments)
}

/// A step under the names the queue knows it by: `play stop` is `play --stop`.
pub(crate) fn meant(args: Vec<String>) -> Vec<String> {
    let written = crate::in_order(typed(&args));
    match super::respell::parse(&mut super::commands(), written.clone()) {
        Ok((_, meant)) if meant != written => meant[1..]
            .iter()
            .map(|word| word.to_string_lossy().into_owned())
            .collect(),
        _ => args,
    }
}

pub(crate) fn read(args: &[String]) -> Result<Commands> {
    Ok(parse(args)?.0.command)
}

pub(crate) fn asks_for_help(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<clap::Error>()
        .is_some_and(|error| !error.use_stderr())
}

fn play_kind(play: &StartStopPlayArgs) -> StepKind {
    if play.push.is_some() {
        StepKind::Change
    } else if play.stop || play.restart {
        StepKind::PlayEnd
    } else {
        StepKind::Session
    }
}

/// What a command leaves behind when nothing on its line says otherwise.
fn usual_kind(command: &str) -> StepKind {
    use StepKind::{Change, Look, Read, Session};

    match command {
        "help" | "ck" | "ss" | "sg" | "sr" | "f" | "tr" | "in" | "bg" | "q" | "v" | "xp" | "pv"
        | "docs" | "ui" | "cs" | "as" | "js" | "lst" | "status" | "lks" => Read,
        "l" | "lc" | "wait" | "sc" | "co" | "rf" | "perf" | "do" => Look,
        "play" | "test" | "inp" | "pr" | "ty" | "go" | "rs" | "re" | "pf" | "dev" | "audio"
        | "fps" | "gfx" | "net" | "so" => Session,
        _ => Change,
    }
}

pub(crate) fn step_kind(args: &[String]) -> StepKind {
    use StepKind::{Change, Read};

    let (cli, matches) = match parse(args) {
        Ok(parsed) => parsed,
        Err(error) if asks_for_help(&error) => return Read,
        Err(_) => {
            let root = super::commands();
            return crate::app::mcp::step_subcommand(args)
                .and_then(|(_, name)| root.find_subcommand(name))
                .map_or(Change, |command| usual_kind(command.get_name()));
        }
    };
    let reads = match cli.command {
        Commands::StartStopPlay(play) => return play_kind(&play),
        Commands::Test(test) => return play_kind(&test.into_play_args()),
        Commands::Input(input) if commands::input_only_waits(&input) => return StepKind::Look,
        Commands::ExecuteLuau(luau) => luau.read_output.is_some(),
        Commands::GetConsoleOutput(console) => !console.clear && !console.follow,
        Commands::RecordReview(args) => args.review.output.is_none(),
        Commands::StudioDevice(args) => {
            args.result.is_none()
                && args.shot.is_none()
                && matches!(args.action.as_str(), "status" | "list")
        }
        Commands::StudioAudio(args) => args.action == crate::studio::audio::Action::Status,
        Commands::StudioFps(args) => args.action == crate::studio::fps::Action::Status,
        Commands::RenderQuality(args) => args.action == "show",
        Commands::NetworkSimulation(args) => matches!(args.action.as_str(), "show" | "presets"),
        Commands::PushEditorChanges(push) => push.verify,
        Commands::ComparePlace(cmp) => !cmp.copy,
        Commands::OpenCloud(cloud) => cloud.reads_only(),
        Commands::StudioReopen(args) => args.check,
        Commands::Daemon(args) => {
            use crate::project::workflows::DaemonCommand;
            matches!(args.command, DaemonCommand::Status(_) | DaemonCommand::List)
        }
        Commands::EditorRevert(args) => args.list || args.preview.is_some() || args.print,
        _ => false,
    };
    if reads {
        Read
    } else {
        usual_kind(matches.subcommand_name().unwrap_or_default())
    }
}

pub(crate) fn check(command: Commands) -> Result<()> {
    match command {
        Commands::ExecuteLuau(luau) => check_luau(luau),
        Commands::ExecuteClientLuau(luau) => check_luau(luau.into_luau_args()?),
        Commands::WaitUntil(wait) => check_wait(&wait),
        Commands::StartStopPlay(play) => check_play(&play).map(drop),
        Commands::Test(test) => check_play(&test.into_play_args()).map(drop),
        Commands::Input(input) => commands::check_input(input),
        Commands::ScriptEdit(edit) => script_edit::check(edit),
        Commands::External(args) => crate::plugins::check(args),
        _ => Ok(()),
    }
}
