//! What a queue asks about a step's command line: whether it can run at all,
//! and what it leaves behind for the steps after it.
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Result, bail};

use super::{Commands, StartStopPlayArgs};
use crate::automation::{commands, script_edit};
use crate::studio::automation::{check_luau, check_play, check_wait};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum StepKind {
    /// Looks something up. Nothing builds on it.
    Read,
    /// Judges files, which later pushes build on.
    Check,
    /// Shows or measures a running Studio. Nothing builds on it.
    Look,
    /// Acts in Studio or in a running Play.
    Session,
    /// Starts Play with what Studio holds.
    Start,
    /// Changes files or settings and sends nothing.
    Edit,
    /// Sends the project's state to Studio or to Roblox.
    Push,
}

impl StepKind {
    /// Whether it leaves a running Play alone and changes nothing.
    pub(crate) fn reads(self) -> bool {
        matches!(self, Self::Read | Self::Check)
    }

    /// Whether later pushes and Play starts build on it.
    pub(crate) fn writes(self) -> bool {
        matches!(self, Self::Edit | Self::Push)
    }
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
    crate::read_arguments(super::commands_for, arguments)
}

/// A step under the names the queue knows it by: `play stop` is `play --stop`.
pub(crate) fn meant(args: Vec<String>) -> Vec<String> {
    let written = crate::in_order(typed(&args));
    match super::respell::parse(super::commands_for, written) {
        Ok((_, meant)) => meant[1..]
            .iter()
            .map(|word| word.to_string_lossy().into_owned())
            .collect(),
        Err(_) => args,
    }
}

#[test]
fn only_a_look_at_the_turns_is_a_read() {
    for (typed, kind) in [
        ("turn", StepKind::Read),
        ("turn Ann", StepKind::Session),
        ("turn --end", StepKind::Session),
        ("do", StepKind::Read),
        ("so -c", StepKind::Session),
    ] {
        let args = typed.split(' ').map(str::to_string).collect::<Vec<_>>();
        assert_eq!(step_kind(&args), kind, "{typed}");
    }
}

#[test]
fn a_question_to_the_guides_may_name_an_option() {
    for (typed, read) in [
        ("docs --saves copy fails", "docs -- --saves copy fails"),
        ("docs play --saves copy", "docs play -- --saves copy"),
        ("docs sync", "docs sync"),
    ] {
        let args = typed.split(' ').map(str::to_string).collect();
        assert_eq!(meant(args).join(" "), read);
    }
}

pub(crate) fn read(args: &[String]) -> Result<Commands> {
    Ok(parse(args)?.0.command)
}

/// Whether a line of words starts with a command or the name of a plugin.
pub(crate) fn names_a_command(args: &[String]) -> bool {
    crate::app::mcp::step_subcommand(args).is_some_and(|(_, name)| {
        super::commands().find_subcommand(name).is_some() || crate::plugins::is_installed(name)
    })
}

pub(crate) fn asks_for_help(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<clap::Error>()
        .is_some_and(|error| !error.use_stderr())
}

/// The turn in Studio that a step asks for, waits for or ends.
pub(crate) fn turn_of(args: &[String]) -> Option<super::TurnArgs> {
    crate::app::mcp::step_subcommand(args).filter(|(_, name)| *name == "turn")?;
    match read(args) {
        Ok(Commands::Turn(turn)) => Some(turn),
        _ => None,
    }
}

fn play_kind(play: &StartStopPlayArgs) -> StepKind {
    if play.push.is_some() {
        StepKind::Push
    } else if play.stop
        || play.probe
        || play.leave
        || play.kill_orphans
        || play.add_players.is_some()
    {
        StepKind::Session
    } else {
        StepKind::Start
    }
}

/// The files and folders that a step names.
pub(crate) fn named_files(args: &[String]) -> Vec<PathBuf> {
    let Ok((_, matches)) = parse(args) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    let mut given = Some(&matches);
    while let Some(options) = given {
        for id in options.ids().map(clap::Id::as_str) {
            if let Ok(Some(paths)) = options.try_get_many::<PathBuf>(id) {
                files.extend(paths.cloned());
            } else if matches!(
                id,
                "file" | "more_files" | "out" | "output" | "path" | "shot"
            ) {
                let texts = options.try_get_many::<String>(id).ok().flatten();
                files.extend(texts.into_iter().flatten().map(PathBuf::from));
            }
        }
        given = options.subcommand().map(|(_, options)| options);
    }
    files
}

/// Whether a step chooses programs that Renium runs, or projects it trusts.
pub(crate) fn chooses_programs(args: &[String]) -> bool {
    match parse(args).map(|(cli, _)| cli.command) {
        Ok(Commands::Config(config)) => config.chooses_programs(),
        Ok(Commands::Plugin(plugin)) => plugin.installs(),
        _ => false,
    }
}

/// Whether a step reads or changes the project's files, so that a read shows
/// whether the edit before it was made.
pub(crate) fn uses_files(args: &[String]) -> bool {
    let root = super::commands();
    crate::app::mcp::step_subcommand(args)
        .and_then(|(_, name)| root.find_subcommand(name))
        .is_some_and(|command| {
            !matches!(
                command.get_name(),
                "help"
                    | "docs"
                    | "cs"
                    | "as"
                    | "js"
                    | "lst"
                    | "status"
                    | "turn"
                    | "ps"
                    | "save"
                    | "lon"
                    | "st"
                    | "collab"
                    | "publish"
                    | "serve"
                    | "upload"
                    | "pd"
                    | "pp"
                    | "pu"
                    | "oc"
                    | "iu"
                    | "access"
            )
        })
}

/// What a step has to do with the state that a wait, a walk or a click brings
/// a Play into.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Ground {
    /// Brings it about, so the steps after one that failed test nothing.
    Lays,
    /// Measures it.
    Needs,
    /// Asks a Play that runs, whatever state it is in.
    Asks,
    /// Ends it for a player or for all, and with it what is still to be seen.
    Ends,
    /// Shows it as it is, or has nothing to do with it.
    Leaves,
}

pub(crate) fn ground(args: &[String]) -> Ground {
    match read(args) {
        Ok(
            Commands::WaitUntil(_)
            | Commands::Goto(_)
            | Commands::Input(_)
            | Commands::Press(_)
            | Commands::Type(_),
        ) => Ground::Lays,
        Ok(Commands::StartStopPlay(_) | Commands::Test(_))
            if step_kind(args) == StepKind::Start =>
        {
            Ground::Lays
        }
        Ok(Commands::StartStopPlay(play)) if play.stop || play.leave => Ground::Ends,
        Ok(Commands::Turn(turn)) if turn.end => Ground::Ends,
        Ok(Commands::ExecuteLuau(luau)) if !luau.edit => Ground::Asks,
        Ok(Commands::ExecuteClientLuau(_)) => Ground::Asks,
        Ok(Commands::Shot(shot)) if shot.run.is_some() && !shot.studio => Ground::Needs,
        Ok(Commands::RecordStart(_) | Commands::PerformanceMonitor(_)) => Ground::Needs,
        Err(error) if !asks_for_help(&error) => {
            match crate::app::mcp::step_subcommand(args).map(|(_, name)| name) {
                Some("wait" | "go" | "inp" | "pr" | "ty") => Ground::Lays,
                _ => Ground::Leaves,
            }
        }
        _ => Ground::Leaves,
    }
}

/// When a command ends by itself, where it takes such a limit.
pub(crate) fn time_limit(args: &[String]) -> Option<Duration> {
    let (cli, matches) = parse(args).ok()?;
    if let Commands::StartStopPlay(play) = &cli.command
        && play.until.is_none()
        && play.client_until.is_none()
        && play.until_console.is_none()
    {
        return None;
    }
    let (_, options) = matches.subcommand()?;
    let mut limits = ["timeout", "until_timeout"].into_iter();
    limits.find_map(|name| {
        let seconds = options.try_get_one::<f64>(name).ok()??;
        Duration::try_from_secs_f64(*seconds).ok()
    })
}

/// What a command leaves behind when nothing on its line says otherwise.
pub(crate) fn usual_kind(command: &str) -> StepKind {
    use StepKind::{Check, Edit, Look, Push, Read, Session, Start};

    match command {
        "--version" | "help" | "ss" | "sg" | "sr" | "f" | "tr" | "in" | "bg" | "bb" | "q" | "v"
        | "xp" | "docs" | "ui" | "cs" | "as" | "js" | "lst" | "status" | "lks" | "dr" => Read,
        "ck" | "pv" => Check,
        "sc" | "rs" | "re" | "rf" | "co" | "perf" | "pf" => Look,
        "l" | "lc" | "wait" | "inp" | "pr" | "ty" | "go" | "dev" | "audio" | "fps" | "gfx"
        | "net" | "so" | "sp" | "turn" => Session,
        "play" | "test" | "do" => Start,
        "ps" | "se" | "me" | "prop" | "del" | "rv" | "rp" | "lon" | "st" | "collab" | "publish"
        | "serve" | "upload" | "save" | "pd" | "pp" | "pu" | "oc" | "iu" | "access" | "tool" => {
            Push
        }
        _ => Edit,
    }
}

/// Whether a command reads or edits instances of the project files, for which
/// it looks up their classes. It leaves the agent files alone.
pub(crate) fn names_classes(command: &str) -> bool {
    const NAMES: &[&str] = &[
        "f", "in", "bg", "bb", "ba", "bs", "br", "mv", "cp", "rn", "bep", "cmp", "ui", "v", "ps",
        "pl",
    ];
    NAMES.contains(&command)
}

/// Whether a command works out something for itself, which can take a while.
pub(crate) fn works_offline(command: &Commands) -> bool {
    match command {
        Commands::CheckLuau(_) | Commands::ComparePlace(_) | Commands::RecordReview(_) => true,
        Commands::Test(test) => test.offline.is_some(),
        Commands::PerformanceMonitor(perf) => perf.reads_captures(),
        _ => false,
    }
}

/// Whether a command changes nothing: neither files nor Studio nor Roblox.
pub(crate) fn only_looks(command: &str, args: &[String]) -> bool {
    let looks = |kind: StepKind| kind.reads() || kind == StepKind::Look;
    looks(usual_kind(command)) || looks(step_kind(args))
}

pub(crate) fn step_kind(args: &[String]) -> StepKind {
    use StepKind::{Edit, Push, Read};

    let (cli, matches) = match parse(args) {
        Ok(parsed) => parsed,
        Err(error) if asks_for_help(&error) => return Read,
        Err(_) => {
            let root = super::commands();
            return crate::app::mcp::step_subcommand(args)
                .and_then(|(_, name)| root.find_subcommand(name))
                .map_or(Edit, |command| usual_kind(command.get_name()));
        }
    };
    let (name, options) = matches.subcommand().unwrap_or(("", &matches));
    let given = |option: &str| matches!(options.try_get_one::<bool>(option), Ok(Some(true)));
    if given("push") || given("apply_studio") || given("save") {
        return Push;
    }
    let reads = match cli.command {
        Commands::StartStopPlay(play) => return play_kind(&play),
        Commands::Test(test) if test.offline.is_some() => return StepKind::Check,
        Commands::Test(test) => return play_kind(&test.into_play_args()),
        Commands::Input(input) if commands::input_only_waits(&input) => return StepKind::Session,
        Commands::Shot(shot) if shot.run.is_some() => return StepKind::Session,
        Commands::ScriptEdit(edit) => return if edit.stays_local() { Edit } else { Push },
        Commands::PushEditorChanges(push) if push.verify => return StepKind::Check,
        Commands::ComparePlace(cmp) if !cmp.copy => return StepKind::Check,
        Commands::External(plugin) => {
            let name = plugin.first().and_then(|name| name.to_str());
            return if name.is_some_and(crate::plugins::is_installed) {
                Push
            } else {
                Edit
            };
        }
        Commands::ExecuteLuau(luau) => luau.read_output.is_some(),
        Commands::Terrain(terrain) => terrain.only_reads(),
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
        Commands::OpenCloud(cloud) => cloud.reads_only(),
        Commands::StudioReopen(args) => args.check,
        Commands::Tool(args) => args.name.is_none() || args.about,
        Commands::Turn(turn) => turn.name.is_none() && !turn.end,
        Commands::Daemon(args) => {
            use crate::project::workflows::DaemonCommand;
            matches!(args.command, DaemonCommand::Status(_) | DaemonCommand::List)
        }
        Commands::EditorRevert(args) => args.list || args.preview.is_some() || args.print,
        Commands::Do(args) => args.names.is_empty() && args.keep.is_none(),
        Commands::Collab(args) => matches!(
            args.action,
            super::CollabAction::Status | super::CollabAction::Invite
        ),
        Commands::PropertyAccess(args) => args.reads_only(),
        _ => false,
    };
    if reads { Read } else { usual_kind(name) }
}

/// `check` of a step in the order of its call; the files say what its Luau
/// finds unless a step before it `writes` them.
pub(crate) fn check_step(command: Commands, project: Option<&Path>, writes: bool) -> Result<()> {
    let mut command = super::rehearse::plain(command)?;
    let chunks = super::rehearse::chunks(&mut command);
    check(command)?;
    match chunks.ok().filter(|_| !writes) {
        Some(chunks) => super::rehearse::refused(project, &chunks).map_or(Ok(()), |why| bail!(why)),
        None => Ok(()),
    }
}

pub(crate) fn check(command: Commands) -> Result<()> {
    match command {
        Commands::ExecuteLuau(luau) => check_luau(luau),
        Commands::ExecuteClientLuau(luau) => check_luau(luau.into_luau_args()?),
        Commands::WaitUntil(wait) => check_wait(&wait),
        Commands::StartStopPlay(play) => check_play(&play).map(drop),
        Commands::Test(test) if test.offline.is_some() => Ok(()),
        Commands::Test(test) => check_play(&test.into_play_args()).map(drop),
        Commands::Input(input) => commands::check_input(input),
        Commands::Shot(shot) => commands::check_shot(&shot),
        Commands::ScriptEdit(edit) => script_edit::check(edit),
        Commands::External(args) => crate::plugins::check(args),
        Commands::Turn(turn) => crate::automation::turn::check(&turn),
        Commands::PerformanceMonitor(perf) => crate::studio::automation::monitor::check(perf),
        _ => Ok(()),
    }
}
