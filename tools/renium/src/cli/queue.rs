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

pub(crate) fn read(args: &[String]) -> Result<Commands> {
    let raw = std::iter::once("rbx")
        .chain(args.iter().map(String::as_str))
        .map(OsString::from)
        .collect();
    let (arguments, _) = crate::rewrite_leading_root_args(raw)?;
    Ok(crate::read_arguments(arguments)?.0.command)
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

pub(crate) fn step_kind(args: &[String]) -> StepKind {
    use StepKind::{Change, Look, Read, Session};

    let command = match read(args) {
        Ok(command) => command,
        Err(error) if asks_for_help(&error) => return Read,
        Err(_) => return Change,
    };
    let (reads, otherwise) = match command {
        Commands::StartStopPlay(play) => (false, play_kind(&play)),
        Commands::Test(test) => (false, play_kind(&test.into_play_args())),
        Commands::Input(input) if commands::input_only_waits(&input) => (false, Look),
        Commands::ExecuteLuau(luau) => (luau.read_output.is_some(), Look),
        Commands::GetConsoleOutput(console) => (!console.clear && !console.follow, Look),
        Commands::RecordReview(args) => (args.review.output.is_none(), Look),
        Commands::ExecuteClientLuau(_)
        | Commands::WaitUntil(_)
        | Commands::Shot(_)
        | Commands::PerformanceMonitor(_) => (false, Look),
        Commands::StudioDevice(args) => (
            args.result.is_none()
                && args.shot.is_none()
                && matches!(args.action.as_str(), "status" | "list"),
            Session,
        ),
        Commands::StudioAudio(args) => {
            (args.action == crate::studio::audio::Action::Status, Session)
        }
        Commands::StudioFps(args) => (args.action == crate::studio::fps::Action::Status, Session),
        Commands::RenderQuality(args) => (args.action == "show", Session),
        Commands::NetworkSimulation(args) => {
            (matches!(args.action.as_str(), "show" | "presets"), Session)
        }
        Commands::Input(_)
        | Commands::Press(_)
        | Commands::Type(_)
        | Commands::Goto(_)
        | Commands::RecordStart(_)
        | Commands::RecordEnd(_)
        | Commands::PerformanceProfile(_)
        | Commands::Studio(_) => (false, Session),
        Commands::PushEditorChanges(push) => (push.verify, Change),
        Commands::ComparePlace(cmp) => (!cmp.copy, Change),
        Commands::OpenCloud(cloud) => (cloud.reads_only(), Change),
        Commands::StudioReopen(args) => (args.check, Change),
        Commands::Daemon(args) => {
            use crate::project::workflows::DaemonCommand;
            (
                matches!(args.command, DaemonCommand::Status(_) | DaemonCommand::List),
                Change,
            )
        }
        Commands::EditorRevert(args) => (args.list || args.preview.is_some() || args.print, Change),
        Commands::Help(_)
        | Commands::CheckLuau(_)
        | Commands::ScriptSearch(_)
        | Commands::ScriptGrep(_)
        | Commands::ScriptRead(_)
        | Commands::How(_)
        | Commands::Find(_)
        | Commands::Tree(_)
        | Commands::Inspect(_)
        | Commands::BytecodeGetProperty(_)
        | Commands::QueryPlace(_)
        | Commands::View(_)
        | Commands::ExplainPath(_)
        | Commands::ProjectValidate(_)
        | Commands::Docs(_)
        | Commands::Ui(_)
        | Commands::ListClients(_)
        | Commands::AssetSearch(_)
        | Commands::JobStatus(_)
        | Commands::LiveStatus(_)
        | Commands::StudioStatus(_)
        | Commands::LinkStatus(_) => return Read,
        _ => return Change,
    };
    if reads { Read } else { otherwise }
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
