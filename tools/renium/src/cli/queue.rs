//! Which commands of a queue leave nothing behind for the next one.
use clap::Parser;

use super::{Cli, Commands};

/// The arguments without leading global flags and a leading project root, which
/// the entry point takes off before the command line is parsed.
fn without_leading_root(mut args: &[String]) -> &[String] {
    loop {
        args = match args {
            [flag, _, rest @ ..]
                if matches!(
                    flag.as_str(),
                    "--daemon"
                        | "--place"
                        | "--project"
                        | "--log-level"
                        | "--color"
                        | "--output-mode"
                        | "--fields"
                ) =>
            {
                rest
            }
            [flag, rest @ ..]
                if flag.starts_with("--daemon=")
                    || flag.starts_with("--place=")
                    || flag.starts_with("--project=")
                    || flag.starts_with("--log-level=")
                    || flag.starts_with("--color=")
                    || flag.starts_with("--output-mode=")
                    || flag.starts_with("--fields=")
                    || matches!(flag.as_str(), "--yes" | "--backtrace" | "--verbose")
                    || (flag.starts_with("-v") && flag[1..].bytes().all(|b| b == b'v')) =>
            {
                rest
            }
            [flag, _, rest @ ..] if matches!(flag.as_str(), "-r" | "--root" | "--project-root") => {
                return rest;
            }
            [flag, rest @ ..]
                if flag.starts_with("--root=") || flag.starts_with("--project-root=") =>
            {
                return rest;
            }
            _ => return args,
        };
    }
}

pub(crate) fn is_lookup(args: &[String]) -> bool {
    read_only(args, false)
}

// A failed syntax check must still block a later push.
pub(crate) fn read_only(args: &[String], include_checks: bool) -> bool {
    let args = without_leading_root(args);
    let cli =
        match Cli::try_parse_from(std::iter::once("rbx").chain(args.iter().map(String::as_str))) {
            Ok(cli) => cli,
            Err(error) => {
                return matches!(
                    error.kind(),
                    clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
                );
            }
        };
    match cli.command {
        Commands::CheckLuau(_) => include_checks,
        Commands::ComparePlace(cmp) => !cmp.copy,
        Commands::GetConsoleOutput(console) => !console.clear && !console.follow,
        Commands::ExecuteLuau(luau) => luau.read_output.is_some(),
        Commands::OpenCloud(cloud) => cloud.reads_only(),
        Commands::StudioReopen(args) => args.check,
        Commands::StudioDevice(args) => {
            args.result.is_none()
                && args.shot.is_none()
                && matches!(args.action.as_str(), "status" | "list")
        }
        Commands::StudioAudio(args) => args.action == crate::studio::audio::Action::Status,
        Commands::StudioFps(args) => args.action == crate::studio::fps::Action::Status,
        Commands::RenderQuality(args) => args.action == "show",
        Commands::NetworkSimulation(args) => matches!(args.action.as_str(), "show" | "presets"),
        Commands::Daemon(args) => {
            use crate::project::workflows::DaemonCommand;
            matches!(args.command, DaemonCommand::Status(_) | DaemonCommand::List)
        }
        Commands::EditorRevert(args) => args.list || args.preview.is_some() || args.print,
        Commands::RecordReview(args) => args.review.output.is_none(),
        Commands::Help(_)
        | Commands::ScriptSearch(_)
        | Commands::ScriptGrep(_)
        | Commands::ScriptRead(_)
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
        | Commands::LinkStatus(_) => true,
        _ => false,
    }
}
