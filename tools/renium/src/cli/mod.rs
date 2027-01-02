use std::collections::BTreeSet;
use std::ffi::OsString;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard};

use clap::builder::{PathBufValueParser, TypedValueParser};
use clap::{ArgAction, Args, CommandFactory, Parser, Subcommand};
use serde::Deserialize;

pub(crate) mod args;
pub(crate) mod config;
#[cfg(test)]
mod covered;
pub(crate) mod dispatch;
mod examples;
pub(crate) mod guides;
pub(crate) mod jobs;
pub(crate) mod performance;
pub(crate) mod queue;
pub(crate) mod rehearse;
pub(crate) mod respell;
pub(crate) mod rojo;
pub(crate) mod syntax;

use crate::app::mcp::checks::quoted;
use crate::app::update;
use crate::automation::commands::{
    ImageUploadArgs, InputArgs, MultiEditArgs, PlaceAddArgs, PlaceRenameArgs, PlaceReorderArgs,
    StudioCloseArgs, StudioReopenArgs, StudioSaveArgs, StudioStatusArgs,
};
use crate::automation::script_edit::ScriptEditArgs;
use crate::bytecode::target::leading_service;
use crate::cli::args::{
    CursorPollArgs, GenerateSourcemapArgs, VcInitArgs, VcMergeArgs, VcTextconvArgs, ViewArgs,
};
use crate::daemon::transport::DEFAULT_DAEMON_CONTROL_PORT;
use crate::project::config as project_config;
use crate::project::workflows;
use crate::roblox::services::{DEFAULT_SYNC_SERVICES, without_game};
use crate::studio::automation::network::Preset;
use crate::system::LockRecover;
use crate::system::path_map::PathMap;

fn players_argument(value: &str) -> Result<u32, String> {
    crate::studio::bridge::BridgeServer::client_number(value)
        .and_then(|number| u32::try_from(number).ok())
        .ok_or_else(|| {
            "give a number of players, or with --leave the player: 2 or Player2".to_string()
        })
}

/// A condition that kept its shell quotes would be a text, which is always
/// true, so it is read without them.
fn condition_argument(value: &str) -> Result<String, String> {
    let text = value.trim();
    let quoted = ['\'', '"'].iter().find_map(|quote| {
        let inner = text.strip_prefix(*quote)?.strip_suffix(*quote)?;
        (!inner.contains(*quote)).then_some(inner)
    });
    match quoted {
        Some(inner) if inner.trim().is_empty() => {
            Err("an empty text is always true; give what must become true, such as Trade.Window or 'Round.State == \"Playing\"'".to_string())
        }
        quoted => Ok(quoted.unwrap_or(value).to_string()),
    }
}

/// A chunk of a play start and its turn: the chunks run as they were typed.
#[derive(Clone, Debug)]
pub(crate) struct Chunk {
    code: String,
    turn: usize,
}

impl Chunk {
    pub(crate) fn runs_before(&self, other: &Self) -> bool {
        self.turn < other.turn
    }
}

impl From<&str> for Chunk {
    fn from(code: &str) -> Self {
        static TURNS: AtomicUsize = AtomicUsize::new(0);
        Self {
            code: code.to_string(),
            turn: TURNS.fetch_add(1, Ordering::Relaxed),
        }
    }
}

impl std::ops::Deref for Chunk {
    type Target = str;

    fn deref(&self) -> &str {
        &self.code
    }
}

/// A save the copy of a test starts with; null takes the key away.
#[derive(Clone, Debug, Deserialize, PartialEq, serde::Serialize)]
pub(crate) struct Seed {
    pub(crate) store: String,
    pub(crate) key: String,
    pub(crate) value: serde_json::Value,
}

pub(crate) fn seed_argument(text: &str) -> Result<Seed, String> {
    const FORM: &str = "give STORE/KEY=JSON as in 'Main/Player_{id}={\"Coins\":5}', or STORE/KEY=null to take the key away";
    let (title, value) = text.split_once('=').ok_or(FORM)?;
    let (store, key) = title.split_once('/').ok_or(FORM)?;
    let value = serde_json::from_str(value)
        .map_err(|error| format!("the value of {title} is not JSON ({error}); {FORM}"))?;
    Ok(Seed {
        store: store.to_string(),
        key: key.to_string(),
        value,
    })
}

fn run_limit_argument(value: &str) -> anyhow::Result<f64> {
    crate::studio::automation::run_limit(value.parse()?)
}

fn film_seconds(value: &str) -> anyhow::Result<f64> {
    let most = crate::studio::automation::recording::LONGEST;
    let seconds = value.parse()?;
    anyhow::ensure!(
        (1.0..=most).contains(&seconds),
        "a film lasts from 1 to {most} seconds"
    );
    Ok(seconds)
}

/// The commands by name, without their options.
pub(crate) fn commands() -> MutexGuard<'static, clap::Command> {
    commands_for(&[])
}

/// The commands, with the options of those `line` or a line before it names.
pub(crate) fn commands_for(line: &[OsString]) -> MutexGuard<'static, clap::Command> {
    let mut commands = COMMANDS.lock_recover();
    let mut read = READ.lock_recover();
    if commands.get_name().is_empty() {
        *commands = names();
        read.clear();
    }
    let named = named_in(&commands, line);
    if !named.is_subset(&read) {
        // What a parse passed down to a command stands in the way of its own.
        read.extend(named);
        *commands = with_options(names(), |at| read.contains(&at));
    }
    commands
}

/// Frees what `commands` keeps until it is asked again.
pub(crate) fn forget_commands() {
    *COMMANDS.lock_recover() = clap::Command::default();
}

static COMMANDS: LazyLock<Mutex<clap::Command>> = LazyLock::new(Mutex::default);
/// The commands whose options `COMMANDS` has, by their place in it.
static READ: Mutex<BTreeSet<usize>> = Mutex::new(BTreeSet::new());

fn named_in(root: &clap::Command, line: &[OsString]) -> BTreeSet<usize> {
    let commands = root.get_subcommands().enumerate();
    commands
        .filter(|(_, command)| {
            let mut names = std::iter::once(command.get_name()).chain(command.get_all_aliases());
            names.any(|name| line.iter().any(|word| *word == *name))
        })
        .map(|(at, _)| at)
        .collect()
}

/// The arguments that name a service, or a path that begins with one.
const SERVICE_ARGUMENTS: &[&str] = &[
    "service",
    "services",
    "service_or_target",
    "service_or_file",
    "query_or_service",
    "target_service",
];

/// The commands as a leading `-r DIR` reads them: the files a person names stay
/// those of the folder the command is typed in, which it leaves for DIR.
pub(crate) fn commands_entering_a_project(line: &[OsString]) -> Box<clap::Command> {
    const FILES: [&str; 20] = [
        "against",
        "base",
        "batch",
        "body_file",
        "bundle",
        "destination",
        "failure_shot",
        "file",
        "image",
        "input",
        "model",
        "ops",
        "other",
        "ours",
        "out",
        "output",
        "png",
        "shot",
        "source_file",
        "theirs",
    ];
    fn typed(path: PathBuf) -> PathBuf {
        let names_no_file = path.to_str().is_some_and(|text| {
            text == "studio" || (text.chars()).all(|c| c.is_ascii_digit() || matches!(c, ':' | '-'))
        });
        if names_no_file {
            path
        } else {
            crate::system::files::place_file_path(&path)
        }
    }
    fn entering(command: clap::Command) -> clap::Command {
        command
            .mut_args(|arg| {
                if arg.get_value_hint() == clap::ValueHint::AnyPath
                    && FILES.contains(&arg.get_id().as_str())
                {
                    arg.value_parser(PathBufValueParser::new().map(typed))
                } else {
                    arg
                }
            })
            .mut_subcommands(entering)
    }
    Box::new(entering(only_for(line)))
}

fn only_for(line: &[OsString]) -> clap::Command {
    let names = names();
    let named = named_in(&names, line);
    with_options(names, |at| named.contains(&at))
}

#[test]
fn a_line_is_read_with_the_options_of_its_own_command() {
    let all = command();
    let options = |command: &clap::Command| {
        let ids = command.get_arguments().map(|arg| arg.get_id().to_string());
        ids.collect::<Vec<_>>()
    };
    for name in ["sg", "fmt", "ps", "f"] {
        let read = only_for(&["rbx".into(), name.into(), "x".into()]);
        for command in read.get_subcommands() {
            let own = all.find_subcommand(command.get_name()).unwrap();
            let expected = if command.get_name() == name {
                options(own)
            } else {
                Vec::new()
            };
            assert_eq!(options(command), expected, "{name}: {}", command.get_name());
        }
    }
}

/// The command a daemon operation serves, as it is typed.
pub(crate) fn command_of(operation: &str) -> String {
    typed(&commands(), operation).to_owned()
}

fn typed<'a>(commands: &'a clap::Command, operation: &'a str) -> &'a str {
    match operation {
        "play-start" => "play -s",
        "play-stop" => "play -x",
        "push-lost" | "review-prepare" => "ps",
        "review-apply" => "rv apply",
        "review-reject" => "rv skip",
        "revert" => "rev",
        "ground-moves" => "bs",
        "play-model" => "mep",
        "place-snapshot" => "cmp studio",
        "update-studios" => "upd",
        "network-simulation" => "net",
        "property-access" => "access",
        "performance-monitor" => "perf",
        "render-quality" => "gfx",
        "studio-audio" => "audio",
        "studio-fps" => "fps",
        "place-publish" => "publish",
        "collab-start" => "collab start",
        "collab-join" => "collab join",
        "collab-stop" => "collab stop",
        "collab-status" => "collab status",
        _ => (commands.find_subcommand(operation)).map_or(operation, clap::Command::get_name),
    }
}

#[test]
fn an_operation_is_named_by_a_command_that_exists() {
    let commands = commands();
    let unknown = |operation: &&str| {
        let command = typed(&commands, operation).split(' ').next().unwrap();
        commands.find_subcommand(command).is_none()
    };
    let operations = crate::automation::registry().iter();
    let unknown: Vec<_> = operations.map(|one| one.name).filter(unknown).collect();
    // No reply names these: they are parts of other requests.
    assert_eq!(
        unknown,
        ["cap", "bind", "context", "unbind", "collab-awareness"]
    );
}

/// The commands with the options of all: for a test, or an answer about many.
pub(crate) fn command() -> clap::Command {
    with_options(names(), |_| true)
}

fn with_options(mut root: clap::Command, chosen: impl Fn(usize) -> bool) -> clap::Command {
    let commands = root.get_subcommands_mut().zip(OPTIONS).enumerate();
    for (_, (command, options)) in commands.filter(|(at, _)| chosen(*at)) {
        let named = std::mem::take(command);
        let about = named.get_about().cloned();
        let mut cmd = options(named);
        if let Some(about) = about {
            cmd = cmd.about(about);
        }
        if cmd
            .get_arguments()
            .any(|arg| arg.get_long() == Some("wait-seconds"))
            && !cmd.get_arguments().any(|arg| {
                arg.get_long() == Some("wait")
                    || arg
                        .get_all_aliases()
                        .is_some_and(|aliases| aliases.contains(&"wait"))
            })
        {
            cmd = cmd.mut_arg("wait_seconds", |arg| arg.visible_alias("wait"));
        }
        *command = cmd.mut_args(
            |arg| match SERVICE_ARGUMENTS.contains(&arg.get_id().as_str()) {
                true => arg.value_parser(|value: &str| {
                    Ok::<_, std::convert::Infallible>(without_game(value).to_string())
                }),
                false => arg,
            },
        );
    }
    root
}

fn names() -> clap::Command {
    let mut command = Line::<Names>::command();
    for (name, examples) in examples::COMMAND_EXAMPLES {
        let subcommand = command
            .find_subcommand_mut(name)
            .expect("command example must name an existing command");
        *subcommand = std::mem::take(subcommand).after_help(*examples);
    }
    command.term_width(0).before_help(
        "New here? Run `rbx init` once in a folder for your game, open the place in Studio, and `rbx lon` keeps the two in sync. `rbx docs` lists the guides; an agent reads the RENIUM.md that init writes for it.",
    ).after_help(
        "Global options (any command):\n  --place <NAME|FILE|ID|GAME:PLACE>  Pin to one Studio place (env: RENIUM_PLACE)\n  --turn <NAME>                 Run as part of your turn in a shared Studio (env: RENIUM_TURN)\n  --project <PATH>              Use this renium.project.jsonc\n  --output-mode text|json|pretty  --fields KEY,KEY  --log-level off|error|warn|info|debug|trace  -v\n  --color auto|always|never  --yes  --backtrace  --daemon <NAME>\n  --headless                    Open places in Studio without a window (needs Rodium)\n\nExamples:\n  rbx f Workspace -n Door\n  rbx pl\n  rbx ps src/StarterGui/Menu.client.luau\n  rbx l \"return game.PlaceId\"\n  rbx sc --studio",
    )
}

#[derive(Parser)]
#[command(author, version, disable_help_subcommand = true)]
pub(super) struct Line<C: Subcommand> {
    #[arg(
        help = "Pin bridge commands to one Studio place by name, place file, placeId, or gameId:placeId (env: RENIUM_PLACE)",
        long,
        global = true,
        hide = true,
        value_name = "NAME|ID|GAME:PLACE"
    )]
    pub(super) place: Option<String>,
    #[arg(
        long,
        global = true,
        hide = true,
        value_name = "NAME",
        help = "Run as part of the turn of this name in a shared Studio (env: RENIUM_TURN)"
    )]
    pub(super) turn: Option<String>,
    #[arg(
        long,
        global = true,
        hide = true,
        value_name = "PATH",
        help = "Use this renium.project.jsonc instead of nearest-project discovery"
    )]
    pub(super) project: Option<PathBuf>,
    #[arg(
        help = "Log verbosity",
        long,
        global = true,
        hide = true,
        value_name = "off|error|warn|info|debug|trace",
        default_value = "info"
    )]
    pub(super) log_level: String,
    #[arg(help = "Increase log verbosity", short, long, global = true, hide = true, action = ArgAction::Count)]
    pub(super) verbose: u8,
    #[arg(
        help = "Color output",
        long,
        global = true,
        hide = true,
        value_name = "auto|always|never",
        default_value = "auto"
    )]
    pub(super) color: String,
    #[arg(help = "Skip confirmation prompts", long, global = true, hide = true)]
    pub(super) yes: bool,
    #[arg(
        help = "Include a backtrace in errors",
        long,
        global = true,
        hide = true
    )]
    pub(super) backtrace: bool,
    #[arg(
        help = "Output format",
        long,
        global = true,
        hide = true,
        value_name = "text|json|pretty",
        default_value = "text"
    )]
    pub(super) output_mode: String,
    #[arg(
        long,
        global = true,
        hide = true,
        value_name = "KEY,KEY",
        value_delimiter = ',',
        help = "Print only these keys of the result and of each record in it"
    )]
    pub(super) fields: Vec<String>,
    #[arg(
        long,
        global = true,
        hide = true,
        value_name = "NAME",
        help = "Use a named Renium daemon"
    )]
    pub(super) daemon: Option<String>,
    #[arg(
        long,
        global = true,
        hide = true,
        value_name = "true|false",
        num_args = 0..=1,
        require_equals = true,
        action = ArgAction::Set,
        default_missing_value = "true",
        help = "Open places in Studio without a window (setting: studioHeadless; needs Rodium)"
    )]
    pub(super) headless: Option<bool>,
    #[command(subcommand)]
    pub(super) command: C,
}

pub(super) type Cli = Line<Commands>;

#[derive(Parser)]
pub(super) struct QueryPlaceArgs {
    #[arg(
        help = "Place or model file to search",
        value_name = "PLACE.rbxl|PLACE.rbxlx|MODEL.rbxm"
    )]
    pub(super) input: PathBuf,
    #[arg(
        help = "What to find, written as for --where; beside --where, or a path beside another filter, the subtree to search",
        value_name = "QUERY"
    )]
    pub(super) query: Option<String>,
    #[command(flatten)]
    pub(super) search: SearchArgs,
    #[arg(
        help = "Text to match in script sources (repeatable: any of them)",
        short,
        long,
        value_name = "TEXT",
        allow_hyphen_values = true
    )]
    pub(super) source: Vec<String>,
    #[arg(
        help = "Print these saved property values for each match (comma separated, or all)",
        short = 'F',
        long,
        value_name = "NAME,NAME|all",
        value_delimiter = ','
    )]
    pub(super) props: Vec<String>,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

/// What `rbx f` finds in the project files and `rbx q` in a place file, and
/// how much of it they show.
#[derive(Args)]
pub(super) struct SearchArgs {
    #[arg(
        long,
        value_name = "FIELD=TEXT",
        help = "Match text anywhere in a saved property or @attribute, ignoring case"
    )]
    pub(super) contains: Option<String>,
    #[arg(
        long,
        value_name = "FIELD,FIELD",
        value_delimiter = ',',
        help = "Count the matches for each value of these properties, @attributes, Parent or ClassName, most frequent first"
    )]
    pub(super) count_by: Vec<String>,
    #[arg(help = "Match exact name (repeatable: any of them)", short, long)]
    pub(super) name: Vec<String>,
    #[arg(
        help = "Match a class and those that inherit from it (repeatable: any of them)",
        short,
        long,
        alias = "class",
        value_delimiter = ','
    )]
    pub(super) class_name: Vec<String>,
    #[arg(
        help = "Match instances with this tag (repeatable: any of them)",
        short,
        long
    )]
    pub(super) tag: Vec<String>,
    #[arg(
        help = "Property filter NAME=VALUE, also Size.Y>50 (repeatable: all of them)",
        short,
        long = "property",
        value_name = "NAME=VALUE",
        alias = "prop"
    )]
    pub(super) properties: Vec<String>,
    #[arg(
        help = "Attribute filter NAME=VALUE (repeatable: all of them)",
        short,
        long = "attribute",
        value_name = "NAME=VALUE"
    )]
    pub(super) attributes: Vec<String>,
    #[arg(
        help = "Find what matches this query: words match names, Lobby.Door a path, an asset ID what uses it, is:Class with what inherits from it, tag:Name, Prop=value (the whole value), Text=*Buy*, Text=\"Play now\", Color=#ff0000, Size.Y>50, `not`, `or`",
        long = "where",
        value_name = "QUERY"
    )]
    pub(super) matching: Option<String>,
    #[arg(help = "Return every match", long)]
    pub(super) all: bool,
    #[arg(help = "Maximum matches", short, long, default_value_t = 20)]
    pub(super) limit: usize,
}

impl SearchArgs {
    /// Where nothing matched: how to search below a service that was given as
    /// a class.
    pub(super) fn service_hint(&self) -> Option<String> {
        let mut classes = self.class_name.iter();
        let service = classes.find(|class| crate::rbx::model::is_service_class(class))?;
        Some(format!(
            "`-c {service}` asks for the service itself; `{service} --where QUERY` searches below it"
        ))
    }
}

#[derive(Clone, Parser)]
pub(super) struct ComparePlaceArgs {
    #[arg(
        long,
        requires = "path",
        value_name = "PLACE_ID:VERSION",
        help = "Label the input snapshot with its published identity"
    )]
    pub(super) source_version: Option<String>,
    #[arg(
        long,
        requires = "path",
        value_name = "PLACE_ID:VERSION",
        help = "Label the target snapshot with its published identity"
    )]
    pub(super) target_version: Option<String>,
    #[arg(long, help = "List every added and removed descendant separately")]
    pub(super) rows: bool,
    #[arg(
        long,
        requires = "path",
        help = "Include world-space bounding boxes of saved parts"
    )]
    pub(super) bounds: bool,
    #[arg(
        long,
        value_name = "PATH",
        help = "Compare this instance subtree: its path, a script's file, or a name only one instance has (repeatable)"
    )]
    pub(super) path: Vec<String>,
    #[arg(long,value_name="FILE",num_args=1..,conflicts_with="full",help="Compare only these script files of two project folders or revisions, by their paths in the project")]
    pub(super) scripts: Vec<PathBuf>,
    #[arg(
        long,
        requires = "scripts",
        help = "Copy the selected scripts from the first project to the second"
    )]
    pub(super) copy: bool,
    #[arg(
        help = "The before state: a place or model file, a project folder, a service's `.renium` file beside another, the alias of one of the project's places, a Git revision of this project such as HEAD or two as main..feature, or `studio` for the open place as it is now",
        value_name = "PLACE.rbxl|FOLDER|ALIAS|REVISION|studio"
    )]
    pub(super) input: PathBuf,
    #[arg(
        value_name = "AGAINST|PATH",
        help = "The after state, in the same forms (default: this project's files), same as --against; then what to compare, same as --path: script files, or paths that start with a service"
    )]
    pub(super) other: Vec<PathBuf>,
    #[arg(
        long,
        value_name = "PLACE.rbxl|FOLDER|ALIAS|REVISION|studio",
        help = "Compare against another place, folder or revision instead of the project files"
    )]
    pub(super) against: Option<PathBuf>,
    #[arg(
        long,
        conflicts_with = "scripts",
        help = "Who changed it, when and what: each commit of a revision's past or of A..B that changed what is compared, the newest first"
    )]
    pub(super) log: bool,
    #[arg(
        long,
        requires = "log",
        value_name = "N",
        default_value = "0",
        help = "Leave out the newest N commits a longer list has looked at; the end of such a list names the command"
    )]
    pub(super) skip: usize,
    #[arg(
        long,
        help = "Compare all saved instances and values, not only scripts; text output and the options below always do"
    )]
    pub(super) full: bool,
    #[arg(
        long,
        help = "Include before/after values and source (may contain secrets)"
    )]
    pub(super) values: bool,
    #[arg(
        long,
        value_name = "CLASS",
        help = "Compare only instances of this class and those derived from it"
    )]
    pub(super) class: Option<String>,
    #[arg(
        long,
        value_name = "NAME,NAME",
        value_delimiter = ',',
        help = "Compare only these properties, engine-managed ones such as PhysicalConfigData included"
    )]
    pub(super) props: Vec<String>,
    #[arg(
        help = "Maximum differences to return",
        short,
        long,
        default_value = "50"
    )]
    pub(super) limit: NonZeroUsize,
    #[arg(
        help = "Return every difference, with the text of scripts only one side has",
        short,
        long
    )]
    pub(super) all: bool,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
    /// The answer is printed as words, the changed lines of scripts included.
    #[arg(skip)]
    pub(super) words: bool,
}

/// Declares the commands, and beside them their `Names` and, in the same order,
/// what adds the `OPTIONS` of each: a line is read by its own command, and the
/// options of all the others took most of the start of every `rbx`.
macro_rules! commands {
    (
        $(#[$meta:meta])* $vis:vis enum $name:ident {
            #[$external:meta] $other:ident($($words:tt)*),
            $($(#[$attribute:meta])* $command:ident $(($($options:tt)*))?,)*
        }
    ) => {
        $(#[$meta])* $vis enum $name {
            #[$external] $other($($words)*),
            $($(#[$attribute])* $command $(($($options)*))?,)*
        }

        #[derive(Subcommand)]
        #[expect(dead_code, reason = "only its commands are asked for")]
        enum Names {
            #[$external] $other($($words)*),
            $($(#[$attribute])* $command,)*
        }

        const OPTIONS: &[fn(clap::Command) -> clap::Command] =
            &[$(commands!(@options $($($options)*)?)),*];
    };
    (@options) => { |command| command };
    (@options $options:ty) => { <$options as Args>::augment_args };
}

commands! {
#[derive(Subcommand)]
pub(super) enum Commands {
    #[command(external_subcommand)]
    External(Vec<OsString>),
    #[command(
        name = "plugin",
        about = "Create, install and inspect plugins that add commands to Renium"
    )]
    Plugin(crate::plugins::PluginArgs),
    #[command(
        name = "ck",
        alias = "check",
        about = "Check Luau syntax and types offline without executing code, name the requires that lead to no module and the names defined nowhere, and rehearse a command (-- COMMAND)"
    )]
    CheckLuau(syntax::CheckArgs),
    #[command(
        name = "fmt",
        alias = "fmt-project",
        about = "Format renium.project.jsonc"
    )]
    FmtProject(project_config::FmtProjectArgs),
    #[command(
        name = "pv",
        alias = "project-validate",
        alias = "validate-project",
        about = "Validate project configuration offline"
    )]
    ProjectValidate(project_config::AdapterProjectArgs),
    #[command(
        name = "xp",
        alias = "explain-path",
        about = "Explain how a path maps to instances"
    )]
    ExplainPath(project_config::ExplainPathArgs),
    #[command(
        name = "cfg",
        alias = "config",
        about = "Read or change Renium settings"
    )]
    Config(project_config::ConfigArgs),
    #[command(
        name = "ad",
        alias = "adapters",
        about = "Build or sync back project adapters"
    )]
    Adapters(project_config::AdaptersArgs),
    #[command(
        name = "ir",
        alias = "import-rojo",
        about = "Convert a Rojo project to renium.project.jsonc"
    )]
    ImportRojo(project_config::ImportRojoArgs),
    #[command(
        name = "init",
        alias = "project-init",
        about = "Create a Renium project here"
    )]
    Init(workflows::InitArgs),
    #[command(
        name = "build",
        alias = "build-project",
        about = "Build a place file from the project"
    )]
    Build(workflows::BuildArgs),
    #[command(
        name = "publish",
        about = "Publish the selected Studio place, or project files with --open-cloud"
    )]
    Publish(crate::project::publish::PublishArgs),
    #[command(
        name = "q",
        alias = "query-place",
        alias = "place-find",
        about = "Search a place file without Studio"
    )]
    QueryPlace(QueryPlaceArgs),
    #[command(
        name = "cmp",
        alias = "compare-place",
        about = "Compare saved places or a place with this project; --full includes instances and properties"
    )]
    ComparePlace(ComparePlaceArgs),
    #[command(
        name = "dr",
        alias = "doctor",
        about = "Check the installation and project"
    )]
    Doctor(workflows::DoctorArgs),
    #[command(
        name = "report",
        alias = "bug",
        about = "Compile a bug report for the Renium developer"
    )]
    Report(crate::app::report::ReportArgs),
    #[command(
        name = "docs",
        alias = "open-docs",
        alias = "doc",
        about = "Print a Renium guide or Roblox's current documentation of an API or topic"
    )]
    Docs(workflows::DocsArgs),
    #[command(name = "dm", alias = "daemon", about = "Manage Renium daemons")]
    Daemon(workflows::DaemonArgs),
    #[command(
        name = "so",
        alias = "studio",
        alias = "open-studio",
        about = "Open a place in Studio"
    )]
    Studio(workflows::StudioArgs),
    #[command(
        name = "ro",
        alias = "studio-open",
        alias = "reopen-studio",
        about = "Reopen the remembered place in Studio"
    )]
    StudioReopen(StudioReopenArgs),
    #[command(
        name = "save",
        alias = "studio-save",
        about = "Save the open place to its file; Studio stays open"
    )]
    StudioSave(StudioSaveArgs),
    #[command(
        name = "sx",
        alias = "studio-close",
        alias = "close-studio",
        about = "Close Studio"
    )]
    StudioClose(StudioCloseArgs),
    #[command(
        name = "status",
        alias = "studio-status",
        about = "Show Studio connection and play state"
    )]
    StudioStatus(StudioStatusArgs),
    #[command(name = "upd", alias = "update", about = "Update Renium")]
    Update(update::UpdateArgs),
    #[command(
        name = "oc",
        alias = "cloud",
        alias = "opencloud",
        about = "Call Roblox Open Cloud APIs"
    )]
    OpenCloud(crate::cloud::command::OpenCloudArgs),
    #[command(hide = true)]
    UpdateHelper(update::UpdateHelperArgs),
    #[command(hide = true, name = "native-package")]
    NativePackage(NativePackageArgs),
    #[command(
        name = "native-probe",
        about = "Read-only compatibility probes for a Studio process or executable"
    )]
    NativeProbe(NativeProbeArgs),
    #[command(
        name = "native-patch",
        about = "Manage signed per-Studio-version native hotfix patches"
    )]
    NativePatch(NativePatchArgs),
    #[command(
        name = "ip",
        alias = "imp",
        alias = "import-path",
        about = "Import a script file or directory into the project"
    )]
    ImportPath(ImportPathArgs),
    #[command(name = "cr", alias = "create", about = "Create an instance")]
    Create(CreateInstanceArgs),
    #[command(
        name = "cp",
        alias = "clone",
        about = "Copy an instance beside itself, or under a parent given as SERVICE.PATH after it"
    )]
    Clone(CloneInstanceCommandArgs),
    #[command(
        name = "mv",
        alias = "move",
        about = "Move an instance to another parent or service"
    )]
    Move(MoveInstanceArgs),
    #[command(name = "rn", alias = "rename", about = "Rename an instance")]
    Rename(RenameInstanceArgs),
    #[command(name = "rm", alias = "remove", about = "Remove an instance")]
    Remove(RemoveInstanceCommandArgs),
    #[command(
        name = "upl",
        visible_alias = "unlink-package-link",
        about = "Unlink a Roblox package and keep its contents",
        aliases = ["dpl", "desync-package-link"]
    )]
    DesyncPackageLink(DesyncPackageLinkCommandArgs),
    #[command(
        name = "pd",
        alias = "package-desync",
        about = "Mark a Roblox package Changed"
    )]
    PackageDesync(PackageActionArgs),
    #[command(
        name = "pp",
        alias = "package-publish",
        about = "Publish a Roblox package (needs user authorization)"
    )]
    PackagePublish(PackageActionArgs),
    #[command(
        name = "pu",
        alias = "package-update",
        alias = "package-revert",
        about = "Revert a Roblox package to its published version"
    )]
    PackageUpdate(PackageActionArgs),
    #[command(
        name = "mip",
        alias = "import-model",
        about = "Import a model file into the project store under a parent (files only; push to apply it in Studio)"
    )]
    ImportModel(ImportModelCommandArgs),
    #[command(
        name = "mep",
        alias = "export-model",
        about = "Export an instance subtree as a model file"
    )]
    ExportModel(ExportModelCommandArgs),
    #[command(name = "pl", alias = "pull", about = "Pull Studio into project files")]
    Pull(PullArgs),
    #[command(
        name = "pi",
        alias = "place-import",
        alias = "import-place",
        about = "Import a saved place file into the project without Studio"
    )]
    ImportPlace(ImportPlaceArgs),
    #[command(
        name = "bd",
        alias = "bridge-daemon",
        about = "Run the bridge daemon",
        hide = true
    )]
    BridgeDaemon(BridgeDaemonArgs),
    #[command(
        name = "ed",
        alias = "explorer-daemon",
        about = "Run the explorer daemon for the editor",
        hide = true
    )]
    ExplorerDaemon(ExplorerDaemonArgs),
    #[command(
        name = "co",
        alias = "get-console-output",
        alias = "console",
        alias = "con",
        alias = "log",
        about = "Read Studio or play console output"
    )]
    GetConsoleOutput(PluginConsoleOutputArgs),
    #[command(
        name = "l",
        alias = "lx",
        alias = "execute-luau",
        alias = "luau",
        about = "Run Luau in Studio (Edit, or the server during Play)"
    )]
    ExecuteLuau(ExecuteLuauArgs),
    #[command(
        name = "lc",
        alias = "execute-client-luau",
        about = "Run Luau on a play client"
    )]
    ExecuteClientLuau(ExecuteClientLuauArgs),
    #[command(
        name = "dev",
        alias = "device",
        alias = "studio-device",
        about = "Simulate phones, tablets and other screens in Edit or your running Play test, one or several in turn"
    )]
    StudioDevice(StudioDeviceArgs),
    #[command(
        name = "net",
        alias = "network",
        about = "Give one client or every later test lag, loss and a slow line, and tell what it received"
    )]
    NetworkSimulation(crate::studio::automation::network::NetworkArgs),
    #[command(
        name = "gfx",
        alias = "quality",
        about = "Show or set Studio render quality for the Edit window or a play client"
    )]
    RenderQuality(crate::studio::automation::render_quality::RenderQualityArgs),
    #[command(
        name = "access",
        about = "Control access to security-protected Studio properties and functions"
    )]
    PropertyAccess(crate::studio::automation::property_access::PropertyAccessArgs),
    #[command(
        name = "perf",
        about = "Say what limits the frame rate, and what drawing, memory and traffic cost, by name"
    )]
    PerformanceMonitor(crate::studio::automation::monitor::MonitorArgs),
    #[command(
        name = "pf",
        alias = "performance-profile",
        alias = "performance",
        about = "Have one player of a test, or all of Studio on Windows, work as slowly as a phone"
    )]
    PerformanceProfile(performance::PerformanceArgs),
    #[command(
        name = "audio",
        about = "Mute Studio audio, or mute automatically while unfocused; recordings have the sound meanwhile"
    )]
    StudioAudio(crate::studio::audio::AudioArgs),
    #[command(hide = true)]
    AudioWorker(crate::studio::audio::WorkerArgs),
    #[command(hide = true)]
    AudioGlobalWorker,
    #[command(
        name = "fps",
        about = "Unlock Studio frame rate regardless of focus, or restore Studio defaults"
    )]
    StudioFps(crate::studio::fps::FpsArgs),
    #[command(hide = true)]
    FpsWorker(crate::studio::fps::WorkerArgs),
    #[command(hide = true)]
    FpsGlobalWorker,
    #[command(hide = true)]
    PerformanceWorker,
    #[command(hide = true)]
    PerformanceHolder(performance::PerformanceHolderArgs),
    #[command(
        name = "as",
        alias = "asset-search",
        about = "Search the Creator Store"
    )]
    AssetSearch(AssetSearchArgs),
    #[command(
        name = "ai",
        alias = "asset-insert",
        about = "Insert a Creator Store asset"
    )]
    AssetInsert(AssetInsertArgs),
    #[command(
        name = "gm",
        alias = "generate-model",
        about = "Generate a model, animation, avatar or texture with AI"
    )]
    GenerateModel(GenerateModelArgs),
    #[command(name = "js", alias = "job-status", about = "Read a creator job")]
    JobStatus(JobStatusArgs),
    #[command(
        name = "tool",
        alias = "studio-tool",
        about = "Run a tool of Studio's own MCP server, or list them"
    )]
    Tool(ToolArgs),
    #[command(
        name = "iu",
        alias = "image-upload",
        about = "Upload pictures, sounds and models to Roblox"
    )]
    ImageUpload(ImageUploadArgs),
    #[command(
        name = "ss",
        alias = "script-search",
        about = "Find scripts containing keywords"
    )]
    ScriptSearch(ScriptSearchArgs),
    #[command(name = "sg", alias = "script-grep", about = "Find text in scripts")]
    ScriptGrep(ScriptGrepArgs),
    #[command(name = "sr", alias = "script-read", about = "Read a script")]
    ScriptRead(ScriptReadArgs),
    #[command(
        name = "se",
        alias = "script-edit",
        about = "Replace text in script files, check their syntax and push them, in one call"
    )]
    ScriptEdit(ScriptEditArgs),
    #[command(
        name = "play",
        alias = "playtest",
        alias = "start-stop-play",
        about = "Start or stop a play session"
    )]
    StartStopPlay(StartStopPlayArgs),
    #[command(
        name = "test",
        about = "Push (optional), run Play, check conditions/results/screenshot, surface errors, and stop the session it started unless --keep-open"
    )]
    Test(TestPlayArgs),
    #[command(
        name = "do",
        about = "Run kept checks again and tell only what changed; without a name, list them"
    )]
    Do(DoArgs),
    #[command(
        name = "cs",
        alias = "clients",
        alias = "studios",
        alias = "list-clients",
        about = "List the open Studio windows, and the players of a running Play"
    )]
    ListClients(ListClientsArgs),
    #[command(
        name = "rv",
        alias = "review",
        alias = "editor-review-decision",
        about = "Decide a pending push review"
    )]
    EditorReviewDecision(EditorReviewDecisionArgs),
    #[command(
        name = "pr",
        alias = "press",
        about = "Press a GUI element in a play client"
    )]
    Press(PressArgs),
    #[command(
        name = "ui",
        alias = "user-interface",
        about = "Print a UI as a tree with its layout, text and colors, or list what a play client shows to press"
    )]
    Ui(UiArgs),
    #[command(name = "ty", alias = "type", about = "Type text into a text box")]
    Type(TypeArgs),
    #[command(
        name = "wait",
        alias = "wait-until",
        about = "Wait until a Luau expression is true"
    )]
    WaitUntil(WaitUntilArgs),
    #[command(
        name = "go",
        alias = "goto",
        about = "Walk and jump the character to parts or positions in order; without Play, plan that way in Edit"
    )]
    Goto(GotoArgs),
    #[command(
        name = "turn",
        about = "Take turns in one Studio with other agents: get in line, see who has it, give it back"
    )]
    Turn(TurnArgs),
    #[command(
        name = "sc",
        alias = "shot",
        alias = "screenshot",
        about = "Screenshot Studio or a play client; without a path the image stays out of the project"
    )]
    Shot(ShotArgs),
    #[command(
        name = "inp",
        alias = "input",
        about = "Run a sequence of input actions"
    )]
    Input(InputArgs),
    #[command(
        name = "sp",
        alias = "studio-plugins",
        about = "List and use what Studio and its plugins show: press buttons, commands and menu items, type and click in panels, answer questions and file dialogs"
    )]
    StudioPlugins(crate::studio::automation::plugins::StudioPluginsArgs),
    #[command(
        name = "rs",
        alias = "record-start",
        about = "Start recording a window; without a path the video stays out of the project"
    )]
    RecordStart(RecordStartArgs),
    #[command(
        name = "re",
        alias = "record-end",
        about = "Stop a recording and render its review image"
    )]
    RecordEnd(RecordEndArgs),
    /// Inspect a saved recording as a timestamped image, without Studio.
    #[command(
        name = "rf",
        alias = "record-review",
        alias = "record-frames",
        about = "Review a recording as frame images, or hear what sounds are like"
    )]
    RecordReview(RecordReviewArgs),
    #[command(
        name = "setup",
        alias = "setup-renium",
        about = "Install or repair the Studio plugin and tell the coding agents here of Renium"
    )]
    Setup(SetupArgs),
    #[command(
        name = "mcp",
        about = "Serve rbx to agents as one MCP tool over stdio, or register that server"
    )]
    Mcp(crate::app::mcp::McpArgs),
    #[command(
        name = "st",
        alias = "studio-change-state",
        about = "Control Studio change tracking (low level)"
    )]
    StudioChangeState(StudioChangeStateArgs),
    #[command(name = "lon", alias = "live-start", about = "Start Live Sync")]
    LiveStart(LiveStartArgs),
    #[command(
        name = "lof",
        alias = "live-stop",
        alias = "loff",
        about = "Stop Live Sync"
    )]
    LiveStop(LiveControlArgs),
    #[command(name = "lst", alias = "live-status", about = "Show Live Sync status")]
    LiveStatus(LiveStatusArgs),
    #[command(
        name = "collab",
        alias = "collaborate",
        about = "Share this project live with other editors"
    )]
    Collab(CollabArgs),
    #[command(
        name = "rp",
        alias = "retry-pending",
        about = "Retry pending Live Sync edits"
    )]
    RetryPending(LiveControlArgs),
    #[command(
        name = "dp",
        alias = "discard-pending",
        about = "Discard pending Live Sync edits"
    )]
    DiscardPending(LiveControlArgs),
    #[command(
        name = "ps",
        alias = "push",
        alias = "push-editor-changes",
        about = "Push project files to Studio"
    )]
    PushEditorChanges(PushEditorChangesArgs),
    #[command(
        name = "prop",
        alias = "apply-editor-property",
        about = "Apply a property change to Studio"
    )]
    ApplyEditorProperty(ApplyEditorPropertyArgs),
    #[command(
        name = "del",
        alias = "apply-editor-delete",
        about = "Delete an instance in Studio"
    )]
    ApplyEditorDelete(ApplyEditorDeleteArgs),
    #[command(
        name = "rev",
        alias = "editor-revert",
        about = "List and restore files that commands overwrote or deleted"
    )]
    EditorRevert(EditorRevertArgs),
    #[command(
        name = "me",
        alias = "multi-edit",
        about = "Replace text in a script file"
    )]
    MultiEdit(MultiEditArgs),
    #[command(name = "f", alias = "find", about = "Find instances in saved data")]
    Find(FindArgs),
    #[command(
        name = "tr",
        alias = "tree",
        about = "Show an instance subtree, or the services and what is in them"
    )]
    Tree(TreeArgs),
    #[command(name = "in", alias = "inspect", about = "Inspect one instance")]
    Inspect(InspectArgs),
    #[command(
        name = "bg",
        alias = "bytecode-get-property",
        alias = "get-property",
        about = "Read a stored property or attribute"
    )]
    BytecodeGetProperty(BytecodeGetPropertyArgs),
    #[command(
        name = "bs",
        alias = "bytecode-set-property",
        alias = "set-property",
        about = "Set a stored property or attribute"
    )]
    BytecodeSetProperty(BytecodeSetPropertyArgs),
    #[command(hide = true)]
    BytecodeApplyPropertyBatch(BytecodeApplyPropertyBatchArgs),
    #[command(
        name = "bss",
        alias = "bytecode-set-source",
        alias = "set-source",
        about = "Set a script source through the store"
    )]
    BytecodeSetSource(BytecodeSetSourceArgs),
    #[command(
        name = "bb",
        alias = "bytecode-explorer-batch",
        alias = "batch",
        about = "Run batched store queries"
    )]
    BytecodeExplorerBatch(BytecodeExplorerBatchArgs),
    #[command(
        name = "ba",
        alias = "bytecode-add-instance",
        alias = "add",
        about = "Add an instance to a store, or apply a batch of store edits"
    )]
    BytecodeAddInstance(BytecodeAddInstanceArgs),
    #[command(
        name = "br",
        alias = "bytecode-remove-instance",
        about = "Remove an instance from a store"
    )]
    BytecodeRemoveInstance(BytecodeRemoveInstanceArgs),
    #[command(
        name = "bem",
        alias = "bytecode-export-model",
        about = "Export a store subtree as a model file"
    )]
    BytecodeExportModel(BytecodeExportModelArgs),
    #[command(
        name = "bep",
        alias = "bytecode-export-place",
        alias = "export-place",
        about = "Build a place file from the stores"
    )]
    BytecodeExportPlace(BytecodeExportPlaceArgs),
    #[command(
        name = "bim",
        alias = "bytecode-import-model",
        about = "Import a model file into a store"
    )]
    BytecodeImportModel(BytecodeImportModelArgs),
    #[command(
        name = "terrain",
        about = "Build terrain from code or height maps, scatter props on it, and judge and draw the saved world from above: holes, places out of reach, things in the air"
    )]
    Terrain(crate::terrain::TerrainArgs),
    #[command(
        name = "wally",
        alias = "sync-wally-packages",
        about = "Install Wally packages into the project"
    )]
    SyncWallyPackages(SyncWallyPackagesArgs),
    #[command(name = "lk", alias = "link-apply", about = "Apply link packages")]
    LinkApply(LinkApplyArgs),
    #[command(name = "lkb", alias = "link-break", about = "Detach a link target")]
    LinkBreak(LinkBreakArgs),
    #[command(name = "lks", alias = "link-status", about = "Show link status")]
    LinkStatus(LinkStatusArgs),
    #[command(name = "lka", alias = "link-add", about = "Add a link target")]
    LinkAdd(LinkAddArgs),
    #[command(
        name = "lkm",
        alias = "link-move-target",
        hide = true,
        about = "Move a link target"
    )]
    LinkMoveTarget(LinkMoveTargetArgs),
    #[command(
        name = "lkp",
        alias = "link-pack",
        about = "Pack an instance subtree as a reusable link package"
    )]
    LinkPack(LinkPackArgs),
    #[command(
        name = "lkd",
        alias = "link-delete-package",
        about = "Delete a link package and handle its existing uses"
    )]
    LinkDeletePackage(LinkDeletePackageArgs),
    #[command(
        name = "bpack",
        alias = "bytecode-repack",
        about = "Upgrade old stores"
    )]
    BytecodeRepack(BytecodeRepackArgs),
    #[command(
        name = "sm",
        alias = "generate-sourcemap",
        about = "Generate or query the sourcemap"
    )]
    GenerateSourcemap(GenerateSourcemapArgs),
    #[command(
        name = "serve",
        about = "Keep the project and Studio in sync while this runs, as `rojo serve` does"
    )]
    RojoServe(rojo::RojoServeArgs),
    #[command(
        name = "sourcemap",
        about = "Write the sourcemap as `rojo sourcemap` does"
    )]
    RojoSourcemap(rojo::RojoSourcemapArgs),
    #[command(
        name = "syncback",
        about = "Take a place file into the project, as `rojo syncback` does"
    )]
    RojoSyncback(rojo::RojoSyncbackArgs),
    #[command(
        name = "upload",
        about = "Build the project and replace a place or model on Roblox with it, as `rojo upload` does"
    )]
    RojoUpload(rojo::RojoUploadArgs),
    #[command(
        name = "vci",
        alias = "vc-init",
        about = "Hold the .renium stores as text in Git, for diffs, blame and reviews"
    )]
    VcInit(VcInitArgs),
    #[command(
        name = "vct",
        alias = "vc-textconv",
        about = "Render a .renium file as text"
    )]
    VcTextconv(VcTextconvArgs),
    #[command(
        name = "vcf",
        alias = "vc-filter",
        hide = true,
        about = "Give Git the text of the stores; `rbx vci` sets it up"
    )]
    VcFilter,
    #[command(name = "v", alias = "view", about = "View a .renium or model file")]
    View(ViewArgs),
    #[command(name = "vcm", alias = "vc-merge", about = "Merge .renium files")]
    VcMerge(VcMergeArgs),
    #[command(
        name = "cpoll",
        alias = "cursor-poll",
        hide = true,
        about = "Poll cursor state for the editor",
        hide = true
    )]
    CursorPoll(CursorPollArgs),
    #[command(
        name = "pa",
        alias = "place-add",
        about = "Add a place to the project; the game already in a single-place project becomes a place beside it"
    )]
    PlaceAdd(PlaceAddArgs),
    #[command(
        name = "pn",
        alias = "place-rename",
        about = "Set the alias of a place, or the id of one that has none (rbx pn PLACE_ID ALIAS)"
    )]
    PlaceRename(PlaceRenameArgs),
    #[command(name = "po", alias = "place-reorder", about = "Reorder places")]
    PlaceReorder(PlaceReorderArgs),
    #[command(name = "help", hide = true, about = "Print help for a command")]
    Help(HelpArgs),
}
}

#[derive(Parser)]
pub(super) struct HelpArgs {
    #[arg(
        help = "Command (and subcommand) whose help to print; none prints rbx --help",
        value_name = "COMMAND"
    )]
    pub(super) command: Vec<String>,
}

/// `rbx help [COMMAND...]` prints the same text as `rbx COMMAND --help`.
pub(crate) fn run_help(args: HelpArgs) -> anyhow::Result<()> {
    let mut arguments = vec![OsString::from("rbx")];
    arguments.extend(args.command.iter().map(OsString::from));
    arguments.push("--help".into());
    match only_for(&arguments).try_get_matches_from(&arguments) {
        Err(error) if error.kind() == clap::error::ErrorKind::DisplayHelp => {
            print!("{error}");
            Ok(())
        }
        Ok(_) | Err(_) => Err(jobs::unknown(&args.command)),
    }
}

#[derive(Clone, clap::Args)]
pub(super) struct BridgeConnectionArgs {
    #[arg(
        help = "Seconds to wait for the open place to connect (a Studio that is starting gets 120 anyway, a place that is not open is an error at once). More than 8 also waits for a turn: while Studio is busy with another request, for `status` until a Studio that hangs answers, and before `play -s`, `test` and Edit changes until the Play running there has ended",
        short,
        long,
        default_value_t = crate::automation::presence::DEFAULT_WAIT_SECONDS
    )]
    pub(super) wait_seconds: f64,
    #[arg(
        help = "Studio bridge ports to try",
        short = 'P',
        long,
        default_value = "8781,8782"
    )]
    pub(super) ports: String,
}

impl BridgeConnectionArgs {
    pub(super) fn local(wait_seconds: f64) -> Self {
        Self {
            wait_seconds,
            ports: "8781,8782".to_string(),
        }
    }
}

#[derive(Parser)]
pub(super) struct BridgeDaemonArgs {
    #[arg(help = "Daemon name", long)]
    pub(super) name: Option<String>,
    #[arg(long = "serve", alias = "keep-alive", hide = true)]
    pub(super) _serve: bool,
    #[arg(help = "Bind address", short = 'H', long, default_value = "127.0.0.1")]
    pub(super) host: String,
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
    #[arg(help = "Daemon control port", long, alias = "ctl-port", default_value_t = DEFAULT_DAEMON_CONTROL_PORT)]
    pub(super) control_port: u16,
    #[arg(long, hide = true)]
    pub(super) report_port: Option<u16>,
    #[arg(long, hide = true, value_name = "PID")]
    pub(super) after: Option<u32>,
    #[arg(
        long,
        help = "Proxy editor requests to the shared daemon over JSON stdin"
    )]
    pub(super) editor_stdio: bool,
    #[arg(
        help = "Exit the editor proxy when this process dies",
        long,
        value_name = "PID"
    )]
    pub(super) parent_pid: Option<u32>,
}

#[derive(Parser)]
pub(super) struct ExplorerDaemonArgs {
    #[command(flatten)]
    pub(super) project: ProjectSourceArgs,
    #[arg(
        help = "Services to watch (comma-separated or repeated)",
        short,
        long,
        value_delimiter = ','
    )]
    pub(super) services: Vec<String>,
    #[arg(
        help = "Exit automatically when this process dies, even if stdin stays open (prevents orphaned explorer daemons when the editor crashes)",
        long,
        value_name = "PID"
    )]
    pub(super) parent_pid: Option<u32>,
}

#[derive(Args, Clone)]
pub(super) struct ProjectSourceArgs {
    #[arg(
        help = "Project root directory",
        short = 'r',
        long,
        alias = "root",
        value_name = "PATH",
        default_value = "."
    )]
    pub(super) project_root: PathBuf,
    #[arg(
        help = "Script source directory",
        short = 'd',
        long = "src",
        alias = "src-dir",
        value_name = "PATH",
        default_value = "src"
    )]
    pub(super) src_root: PathBuf,
}

impl ProjectSourceArgs {
    /// The project in the working directory with the default source folder,
    /// as a command run without `-r`/`-d` sees it.
    pub(crate) fn current() -> Self {
        Self::at(Path::new("."))
    }

    pub(crate) fn at(root: &Path) -> Self {
        Self {
            project_root: root.to_path_buf(),
            src_root: PathBuf::from("src"),
        }
    }
}

impl BridgeConnectionArgs {
    pub(crate) fn default_connection() -> Self {
        Self {
            wait_seconds: crate::automation::presence::DEFAULT_WAIT_SECONDS,
            ports: "8781,8782".to_string(),
        }
    }

    pub(crate) fn waits_for_turn(&self) -> bool {
        crate::automation::presence::waits_for_turn(self.wait_seconds)
    }
}

#[derive(Parser)]
pub(super) struct FindArgs {
    #[command(flatten)]
    pub(super) search: SearchArgs,
    #[arg(long, help = "Search all saved services")]
    pub(super) all_services: bool,
    #[arg(
        help = "Service or path to search below (several services as A,B), or what to find in every saved service"
    )]
    pub(super) query_or_service: Option<String>,
    #[arg(
        help = "What to find, written as for --where; beside --where, or a path beside another filter, the subtree to search"
    )]
    pub(super) query: Option<String>,
    #[command(flatten)]
    pub(super) project: ProjectSourceArgs,
    #[arg(
        help = "Services to search (comma-separated or repeated)",
        short,
        long,
        value_delimiter = ','
    )]
    pub(super) service: Vec<String>,
    #[arg(
        help = "Search only this subtree (settings ID or path)",
        short = 'I',
        long = "parent",
        aliases = ["parent-settings-id", "parent-id"],
        value_name = "ID|PATH"
    )]
    pub(super) parent_settings_id: Option<String>,
    #[arg(
        help = "Search only this subtree, dotted path or JSON string array",
        long,
        alias = "path-json"
    )]
    pub(super) path: Option<String>,
    #[arg(
        help = "Sibling ordinals (JSON array) for duplicate names in --path",
        long
    )]
    pub(super) ords: Option<String>,
    #[arg(
        help = "Detail level: compact, summary, detail or full",
        short,
        long,
        default_value = "compact"
    )]
    pub(super) output: String,
    #[arg(
        help = "Fields or preset to return (comma-separated or repeated)",
        short = 'F',
        long,
        alias = "props",
        value_delimiter = ',',
        default_value = FIND_DEFAULT_FIELDS
    )]
    pub(super) fields: Vec<String>,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

#[derive(Default, Parser)]
pub(super) struct HighLevelTargetArgs {
    #[arg(
        help = "Service, SERVICE.PATH, a file, the end of a path or a name; the target when the service is given with --service"
    )]
    pub(super) service_or_target: Option<String>,
    #[arg(help = "Service that owns the target", short, long)]
    pub(super) service: Option<String>,
    #[command(flatten)]
    pub(super) selector: BytecodeInstanceSelectorArgs,
}

impl HighLevelTargetArgs {
    pub(super) fn names_nothing(&self) -> bool {
        let by = &self.selector;
        let words = [
            &self.service_or_target,
            &self.service,
            &by.target,
            &by.settings_id,
            &by.name,
            &by.class_name,
            &by.path_segments_json,
        ];
        words.iter().all(|word| word.is_none()) && by.index.is_none()
    }
}

/// The fields `rbx f` shows when none are asked for.
pub(crate) const FIND_DEFAULT_FIELDS: &str = "lookup,ords";

/// The fields `rbx tr` shows when none are asked for.
pub(crate) const TREE_DEFAULT_FIELDS: &str = "tree,ords";

pub(crate) const INSPECT_DEFAULT_FIELDS: &str = "brief,ords";

#[derive(Parser)]
pub(super) struct TreeArgs {
    #[command(flatten)]
    pub(super) target: HighLevelTargetArgs,
    #[arg(
        help = "More targets, each printed after the other; without any, every service",
        value_name = "TARGET",
        num_args = 0..
    )]
    pub(super) more_targets: Vec<String>,
    #[command(flatten)]
    pub(super) project: ProjectSourceArgs,
    #[arg(help = "Levels of children to include", long, default_value_t = 1)]
    pub(super) depth: usize,
    #[arg(help = "Maximum nodes", short, long)]
    pub(super) limit: Option<usize>,
    #[arg(
        help = "Detail level: compact, summary, detail or full",
        short,
        long,
        default_value = "compact"
    )]
    pub(super) output: String,
    #[arg(
        help = "Fields or preset to return (comma-separated or repeated)",
        short = 'F',
        long,
        value_delimiter = ',',
        default_value = TREE_DEFAULT_FIELDS
    )]
    pub(super) fields: Vec<String>,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

#[derive(Parser)]
pub(crate) struct InspectArgs {
    #[command(flatten)]
    pub(super) target: HighLevelTargetArgs,
    #[arg(
        help = "More targets, each printed after the other, or properties to read of the one before",
        value_name = "TARGET",
        num_args = 0..
    )]
    pub(super) more_targets: Vec<String>,
    #[command(flatten)]
    pub(super) project: ProjectSourceArgs,
    #[arg(
        help = "Detail level: compact, summary, detail or full",
        short,
        long,
        default_value = "compact"
    )]
    pub(super) output: String,
    #[arg(
        help = "Fields or preset to return (comma-separated or repeated)",
        short = 'F',
        long,
        value_delimiter = ',',
        default_value = INSPECT_DEFAULT_FIELDS
    )]
    pub(super) fields: Vec<String>,
    #[arg(
        help = "Not taken here: `rbx tr SERVICE TARGET --depth N` shows the levels below an instance",
        long,
        value_name = "N",
        hide = true
    )]
    pub(super) depth: Option<usize>,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

#[derive(Parser)]
pub(super) struct PluginConsoleOutputArgs {
    /// Without the errors the caller has heard of, which it names in short.
    #[arg(skip)]
    pub(super) untold: bool,
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
    #[arg(help = "Maximum entries", short = 'n', long, default_value_t = 50)]
    pub(super) limit: usize,
    #[arg(
        help = "Only entries after this sequence number",
        short,
        long,
        alias = "since",
        default_value_t = 0
    )]
    pub(super) since_seq: u64,
    #[arg(long, hide = true)]
    pub(super) from_oldest: bool,
    #[arg(help = "Clear the buffer after reading", short, long)]
    pub(super) clear: bool,
    #[arg(help = "Read a play client console", long)]
    pub(super) client: bool,
    #[arg(help = "Read the play server console", long, conflicts_with_all = ["client", "player", "all"])]
    pub(super) server: bool,
    #[arg(
        help = "Read the play server and every play client console in one call",
        long,
        conflicts_with_all = ["server", "client", "player", "follow"]
    )]
    pub(super) all: bool,
    #[arg(
        help = "Play client by name, index or runtimeId",
        short,
        long,
        value_name = "NAME|N"
    )]
    pub(super) player: Option<String>,
    #[arg(help = "Keep streaming new entries", short, long)]
    pub(super) follow: bool,
    #[arg(
        help = "Only entries matching this case-insensitive regex (plain text when -F)",
        long,
        value_name = "PATTERN",
        allow_hyphen_values = true
    )]
    pub(super) grep: Option<String>,
    #[arg(help = "Treat --grep as plain text", short = 'F', long)]
    pub(super) fixed: bool,
    #[arg(
        help = "Only entries of these levels (comma-separated or repeated): error, warn, info, output",
        long,
        value_name = "LEVEL",
        value_delimiter = ',',
        value_parser = ["error", "warn", "warning", "info", "output", "print"],
        hide_possible_values = true,
        ignore_case = true
    )]
    pub(super) level: Vec<String>,
    #[arg(
        help = "Only the errors, of the server and every client unless one is named",
        short,
        long,
        conflicts_with = "level"
    )]
    pub(super) errors: bool,
    #[arg(help = "Poll interval while following", long, default_value_t = 200)]
    pub(super) interval_ms: u64,
}

#[derive(Parser)]
pub(super) struct ExecuteLuauArgs {
    #[arg(long,value_name="CACHE_FILE",conflicts_with_all=["file","code","inline_code","collect","detach"],help="Read a cached Luau result without Studio")]
    pub(super) read_output: Option<PathBuf>,
    #[arg(
        long,
        default_value_t = 0,
        requires = "read_output",
        help = "Skip this many matching characters"
    )]
    pub(super) offset: usize,
    #[arg(
        long,
        requires = "read_output",
        help = "Only read cached lines containing this text"
    )]
    pub(super) grep: Option<String>,
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
    #[arg(
        help = "Luau code (- for stdin)",
        short = 'e',
        long,
        allow_hyphen_values = true
    )]
    pub(super) code: Option<String>,
    #[arg(help = "Luau code (- for stdin)", value_name = "LUAU", allow_hyphen_values = true, conflicts_with_all = ["code", "file"])]
    pub(super) inline_code: Option<String>,
    #[arg(help = "Luau file to run", short, long, value_name = "PATH")]
    pub(super) file: Option<PathBuf>,
    #[arg(help = "Run on a play client", short, long)]
    pub(super) client: bool,
    #[arg(
        help = "Play client by name, number or runtimeId; with --server the player that `me` is there",
        short,
        long,
        value_name = "NAME|N"
    )]
    pub(super) player: Option<String>,
    #[arg(
        help = "Run on the play server only; fails instead of falling back to Edit",
        long,
        conflicts_with_all = ["client", "edit"]
    )]
    pub(super) server: bool,
    #[arg(
        help = "Run in the Edit window even while Play is running",
        long,
        conflicts_with_all = ["client", "player"]
    )]
    pub(super) edit: bool,
    /// An edit of Renium's own, which stays out of Studio's undo.
    #[arg(skip)]
    pub(super) own_edit: bool,
    /// The tracking lease under which Studio takes that for no change of its
    /// own, as `LeasedBaseline::run` gives it.
    #[arg(skip)]
    pub(super) tracking: Option<serde_json::Value>,
    #[arg(
        help = "Seconds before the run is cancelled, up to 3600; what it printed so far comes back [default: 10, more for code that sleeps or waits in a loop]",
        short,
        long,
        value_parser = run_limit_argument
    )]
    pub(super) timeout: Option<f64>,
    #[arg(
        help = "A value the code reads from `...`: JSON, so 5 is a number, or any other text as a string (repeat for more)",
        short,
        long,
        value_name = "VALUE",
        allow_hyphen_values = true,
        conflicts_with = "collect"
    )]
    pub(super) arg: Vec<String>,
    #[command(flatten)]
    pub(super) at_once: AtOnceArgs,
    /// The value `rbx lc --server` reads before and after the run.
    #[arg(skip)]
    pub(super) watched: Option<String>,
    #[arg(
        help = "Write the result to this file and print one line about it",
        short,
        long,
        value_name = "FILE",
        conflicts_with = "detach"
    )]
    pub(super) out: Option<PathBuf>,
    #[command(flatten)]
    pub(super) runner: LuauRunnerArgs,
}

#[derive(Parser)]
pub(super) struct ExecuteClientLuauArgs {
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
    #[arg(
        help = "Luau code (- for stdin)",
        required_unless_present_any = ["collect", "file"],
        allow_hyphen_values = true
    )]
    pub(super) code: Option<String>,
    #[arg(help = "Play client by name, index or runtimeId [default: 1]")]
    pub(super) player: Option<String>,
    #[arg(hide = true)]
    pub(super) unexpected: Vec<String>,
    #[arg(
        help = "Play client by name, index or runtimeId (same as positional PLAYER)",
        short = 'p',
        long = "player",
        value_name = "PLAYER"
    )]
    pub(super) player_flag: Option<String>,
    #[arg(
        help = "Luau file to run instead of CODE",
        short,
        long,
        value_name = "PATH",
        conflicts_with = "collect"
    )]
    pub(super) file: Option<PathBuf>,
    #[arg(
        help = "Seconds before the run is cancelled, up to 3600; what it printed so far comes back [default: 10, more for code that sleeps or waits in a loop]",
        short,
        long,
        value_parser = run_limit_argument
    )]
    pub(super) timeout: Option<f64>,
    #[arg(
        help = "A value the code reads from `...`: JSON, so 5 is a number, or any other text as a string (repeat for more)",
        short,
        long,
        value_name = "VALUE",
        allow_hyphen_values = true,
        conflicts_with = "collect"
    )]
    pub(super) arg: Vec<String>,
    #[command(flatten)]
    pub(super) at_once: AtOnceArgs,
    #[arg(
        help = "A value on the server, read before the run and once it has settled after it: 'me.leaderstats.Coins.Value', where `me` is this client",
        long,
        value_name = "LUAU",
        allow_hyphen_values = true,
        conflicts_with_all = ["collect", "detach"]
    )]
    pub(super) server: Option<String>,
    #[arg(
        help = "Write the result to this file and print one line about it",
        short,
        long,
        value_name = "FILE",
        conflicts_with = "detach"
    )]
    pub(super) out: Option<PathBuf>,
    #[command(flatten)]
    pub(super) runner: LuauRunnerArgs,
}

#[derive(Default, clap::Args)]
pub(super) struct AtOnceArgs {
    #[arg(
        help = "Run the code N times at once and answer with how often each result came",
        long,
        value_name = "N",
        value_parser = clap::value_parser!(u32).range(1..=1000),
        conflicts_with_all = ["collect", "detach"]
    )]
    pub(super) times: Option<u32>,
}

impl ExecuteClientLuauArgs {
    /// `lc` positionals are CODE then PLAYER, or PLAYER alone after
    /// `--collect NAME` or `-f PATH`. Misplaced values are rejected with a
    /// corrected command instead of running a player index as code.
    pub(super) fn into_luau_args(mut self) -> anyhow::Result<ExecuteLuauArgs> {
        if self.code.as_deref() == Some("--console") {
            anyhow::bail!(
                "Read console entries with `rbx co --client -p {} -n {}`",
                self.player_flag.as_deref().unwrap_or("1"),
                self.player.as_deref().unwrap_or("30")
            );
        }
        let player_hint = [
            self.player_flag.as_deref(),
            self.player.as_deref(),
            self.code.as_deref(),
        ]
        .into_iter()
        .flatten()
        .find(|value| is_player_index(value))
        .unwrap_or("1");
        if let Some(file) = self.file.as_deref() {
            let looks_like_code = |value: &str| {
                value == "-" || value.contains(|c: char| c.is_whitespace() || "()=".contains(c))
            };
            if self.player.is_some()
                || !self.unexpected.is_empty()
                || self.code.as_deref().is_some_and(looks_like_code)
            {
                anyhow::bail!(
                    "-f takes the file and an optional PLAYER, no code: rbx lc -f {} {player_hint}",
                    file.display()
                );
            }
            if self.player_flag.is_some() && self.code.is_some() {
                anyhow::bail!(
                    "Specify the client player once (either -p PLAYER or positional PLAYER): rbx lc -f {} {player_hint}",
                    file.display()
                );
            }
            self.player = self.player_flag.take().or_else(|| self.code.take());
        } else if let Some(name) = self.runner.collect.as_deref() {
            if self.player.is_some() || !self.unexpected.is_empty() {
                anyhow::bail!(
                    "--collect takes no code, only NAME and an optional PLAYER: rbx lc --collect {} {player_hint}",
                    quoted(name)
                );
            }
            if self.player_flag.is_some() && self.code.is_some() {
                anyhow::bail!(
                    "Specify the client player once (either -p PLAYER or positional PLAYER): rbx lc --collect {} {player_hint}",
                    quoted(name)
                );
            }
            self.player = self.player_flag.take().or_else(|| self.code.take());
        } else {
            let example = match self.runner.detach.as_deref() {
                Some(name) => {
                    format!("rbx lc --detach {} \"CODE\" {player_hint}", quoted(name))
                }
                None => format!("rbx lc \"CODE\" {player_hint}"),
            };
            if self.code.as_deref().is_some_and(is_player_index) {
                anyhow::bail!("lc takes the Luau code before the player: {example}");
            }
            if let Some(extra) = self.unexpected.first() {
                anyhow::bail!(
                    "lc takes CODE and an optional PLAYER; unexpected extra argument {extra:?} (quote the whole code as one argument): {example}"
                );
            }
            if self.player_flag.is_some() && self.player.is_some() {
                anyhow::bail!(
                    "Specify the client player once (either -p PLAYER or positional PLAYER): {example}"
                );
            }
            if self.player.is_none() {
                self.player = self.player_flag.take();
            }
        }
        Ok(ExecuteLuauArgs {
            read_output: None,
            offset: 0,
            grep: None,
            bridge: self.bridge,
            code: self.code,
            inline_code: None,
            file: self.file,
            client: self.player.is_none(),
            player: self.player,
            server: false,
            edit: false,
            own_edit: false,
            tracking: None,
            timeout: self.timeout,
            arg: self.arg,
            at_once: self.at_once,
            watched: self.server,
            out: self.out,
            runner: self.runner,
        })
    }
}

fn is_player_index(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

#[derive(Parser, Default)]
pub(super) struct LuauRunnerArgs {
    #[arg(
        long,
        value_name = "NAME",
        help = "During Play, return once the code first yields and keep its threads running; it records into the `state` table"
    )]
    pub(super) detach: Option<String>,
    #[arg(
        long,
        value_name = "NAME",
        conflicts_with = "detach",
        help = "Read a detached runner's state, output and final result (lc: --collect NAME [PLAYER])"
    )]
    pub(super) collect: Option<String>,
    #[arg(
        long,
        requires = "collect",
        help = "With --collect, stop and remove the runner"
    )]
    pub(super) stop: bool,
    #[arg(
        long,
        requires = "detach",
        value_name = "SECONDS",
        default_value_t = 600.0,
        value_parser = run_limit_argument,
        help = "Seconds a detached runner stays alive, up to 3600"
    )]
    pub(super) lifetime: f64,
    /// Set for a run the user issued: how many seconds its connections and
    /// scheduled threads stay alive during Play after the chunk returns.
    #[arg(skip)]
    pub(super) keep_alive: Option<f64>,
}

#[derive(Parser)]
pub(super) struct StudioDeviceArgs {
    #[arg(
        help = "list, status, set, or off to end the simulation (stop, none, clear and reset do too)",
        default_value = "status",
        value_parser = crate::studio::automation::device::parse_action
    )]
    pub(super) action: String,
    #[arg(
        help = "With set: device names or ids. Several run in turn, the last one stays; off is Studio without a device",
        value_name = "DEVICE"
    )]
    pub(super) devices: Vec<String>,
    #[arg(
        short,
        long,
        help = "Play client name or index; every client without it"
    )]
    pub(super) player: Option<String>,
    #[arg(
        help = "Evaluate this Luau expression/chunk on the client (in Edit without Play) once each device's screen settled",
        long,
        value_name = "LUAU",
        allow_hyphen_values = true
    )]
    pub(super) result: Option<String>,
    #[arg(
        help = "Capture each device; pass FILE.png only to keep the pictures (with several devices or clients FILE gets their names appended)",
        long,
        value_name = "FILE.png"
    )]
    pub(super) shot: Option<Option<PathBuf>>,
    #[arg(
        help = "Capture this closed screen or window on each device, as `rbx sc --preview` does",
        long,
        value_name = "PATH"
    )]
    pub(super) preview: Option<String>,
    #[arg(
        long = "language",
        value_name = "de,ar",
        value_delimiter = ',',
        requires = "preview",
        help = "Check the preview in these languages on each device, as `rbx sc --language` does"
    )]
    pub(super) languages: Vec<String>,
    #[command(flatten)]
    pub(super) screen: ScreenReadArgs,
    #[arg(
        long,
        help = "portrait, landscape, landscape-left, landscape-right, landscape-sensor, or sensor"
    )]
    pub(super) orientation: Option<String>,
    #[arg(
        long = "scaling",
        alias = "scaling-mode",
        value_name = "MODE",
        help = "physical, actual, or fit"
    )]
    pub(super) scaling_mode: Option<String>,
    #[arg(
        long,
        value_name = "WIDTHxHEIGHT",
        help = "Override the simulated resolution"
    )]
    pub(super) resolution: Option<String>,
    #[arg(
        long,
        alias = "density",
        value_name = "DENSITY",
        help = "Override pixels per inch"
    )]
    pub(super) pixel_density: Option<f64>,
    #[arg(
        long,
        help = "Return the full record: native size, density, scaling and Player Emulator state"
    )]
    pub(super) details: bool,
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
}

#[derive(Parser)]
pub(super) struct AssetSearchArgs {
    #[arg(
        help = "Search text, the ids of assets to tell what they are, or both",
        required = true
    )]
    pub(super) query: Vec<String>,
    #[arg(help = "Maximum results", short, long, default_value_t = 5)]
    pub(super) limit: u32,
    #[arg(
        help = "Asset type to search",
        long = "type",
        default_value = "Model",
        ignore_case = true
    )]
    pub(super) asset_type: crate::cloud::assets::named::StoreType,
    #[arg(
        help = "Only assets of this user, by name or ID; the sounds of ProSoundEffects and the music of APMOfficial play in every game",
        long
    )]
    pub(super) creator: Option<String>,
    #[arg(help = "Continue from a previous result cursor", long)]
    pub(super) cursor: Option<String>,
    #[arg(
        help = "Everything the store says of each result: description, votes, mesh and script counts; of a sound also its loudness, hits and loop",
        long
    )]
    pub(super) details: bool,
    #[arg(
        help = "Show what the results look like, side by side in their order; pass FILE.png only to keep the picture",
        long,
        value_name = "FILE.png"
    )]
    pub(super) shot: Option<Option<PathBuf>>,
}

#[derive(Parser)]
pub(super) struct AssetInsertArgs {
    #[arg(
        help = "Assets to insert: the ID, rbxassetid://ID or store link of each",
        required = true,
        value_parser = crate::cloud::assets::named::given_id
    )]
    pub(super) asset_id: Vec<NonZeroU64>,
    #[arg(
        help = "Parent path in Studio; missing folders are made",
        long,
        default_value = "Workspace"
    )]
    pub(super) parent: String,
    #[arg(
        help = "Name for the inserted instance; repeat it for the next assets",
        long
    )]
    pub(super) name: Vec<String>,
    #[arg(
        help = "Refuse the asset unless it is of this type (Model, Decal, Audio, ...)",
        long = "type"
    )]
    pub(super) asset_type: Option<String>,
    #[arg(help = "Return the job result when ready (up to 120 seconds)", long, num_args=0..=1, default_missing_value="120", value_name="SECONDS")]
    pub(super) wait_job: Option<f64>,
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
}

/// What `rbx gm` makes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum MadeKind {
    Mesh,
    #[value(help = "A ProceduralModel of simple parts")]
    Parts,
    #[value(help = "An R15 animation, published for its asset ID")]
    Animation,
    #[value(help = "A rigged R15 character")]
    Avatar,
    #[value(help = "A new look for the MeshPart or Model at --on")]
    Texture,
}

impl MadeKind {
    pub(crate) fn name(self) -> String {
        let value = clap::ValueEnum::to_possible_value(&self);
        value.map_or_else(String::new, |value| value.get_name().to_string())
    }
}

#[derive(Parser)]
pub(crate) struct ToolArgs {
    #[arg(help = "Tool to run; without one they are listed", value_name = "TOOL")]
    pub(crate) name: Option<String>,
    #[arg(
        help = "Arguments of the tool, or one JSON object with all of them",
        value_name = "NAME=VALUE"
    )]
    pub(crate) arguments: Vec<String>,
    #[arg(help = "Show what the tool does and takes instead", long)]
    pub(crate) about: bool,
    #[arg(
        help = "Wait up to this long for the answer, 100 by default and at most 120; then `rbx js` has it",
        long,
        value_name = "SECONDS"
    )]
    pub(crate) wait_job: Option<f64>,
    #[command(flatten)]
    pub(crate) bridge: BridgeConnectionArgs,
}

#[derive(Parser)]
pub(crate) struct GenerateModelArgs {
    #[arg(help = "Description of what to generate")]
    pub(super) prompt: Option<String>,
    #[arg(help = "What to make", long, value_enum, default_value = "mesh")]
    pub(super) kind: MadeKind,
    #[arg(
        help = "Reference picture, a PNG or JPEG file",
        long,
        value_name = "FILE"
    )]
    pub(super) image: Option<PathBuf>,
    #[arg(
        help = "Reference image asset ID",
        long,
        value_parser = crate::cloud::assets::named::given_id
    )]
    pub(super) image_asset_id: Option<NonZeroU64>,
    #[arg(help = "Parent path in Studio; missing folders are made", long)]
    pub(super) parent: Option<String>,
    #[arg(help = "Name of what is generated", long)]
    pub(super) name: Option<String>,
    #[arg(
        help = "Size in studs",
        long,
        value_name = "X,Y,Z",
        allow_hyphen_values = true
    )]
    pub(super) size: Option<String>,
    #[arg(help = "At most this many triangles, 12 to 20000", long)]
    pub(super) max_triangles: Option<u32>,
    #[arg(help = "Whether it gets textures", long)]
    pub(super) generate_textures: Option<bool>,
    #[arg(
        help = "A part the model is to consist of, such as Lid; repeat it for up to 8",
        long = "part"
    )]
    pub(super) parts: Vec<String>,
    #[arg(help = "`explicit` refuses a request without --part", long)]
    pub(super) segmentation: Option<String>,
    #[arg(help = "Leave parts unanchored", long)]
    pub(super) unanchored: bool,
    #[arg(help = "Length of the animation, 1 to 30", long)]
    pub(super) seconds: Option<f64>,
    #[arg(
        help = "Asset ID of an R6 animation to remake for R15",
        long,
        value_name = "ID",
        value_parser = crate::cloud::assets::named::given_id
    )]
    pub(super) from: Option<NonZeroU64>,
    #[arg(
        help = "Path of the MeshPart or Model a texture is for",
        long,
        value_name = "PATH"
    )]
    pub(super) on: Option<String>,
    #[arg(help = "Return the job result when ready (up to 120 seconds)", long, num_args=0..=1, default_missing_value="120", value_name="SECONDS")]
    pub(super) wait_job: Option<f64>,
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
}

#[derive(Parser)]
pub(super) struct JobStatusArgs {
    #[arg(help = "Creator job ID")]
    pub(super) job_id: String,
    #[arg(help = "Seconds to wait for completion", long, default_value_t = 0.0)]
    pub(super) wait_seconds: f64,
}

/// A text to search for, which may start with a hyphen. A word in the form of
/// an option is refused as one the command does not have.
#[derive(Clone)]
struct SearchText;

impl clap::builder::TypedValueParser for SearchText {
    type Value = String;

    fn parse_ref(
        &self,
        command: &clap::Command,
        arg: Option<&clap::Arg>,
        value: &std::ffi::OsStr,
    ) -> Result<String, clap::Error> {
        let text = clap::builder::StringValueParser::new().parse_ref(command, arg, value)?;
        let word = text.split('=').next().unwrap_or_default();
        let name = word.strip_prefix("--").or_else(|| word.strip_prefix('-'));
        let is_option = name.is_some_and(|name| {
            name.starts_with(|first: char| first.is_ascii_alphabetic())
                && name
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
        });
        if !is_option {
            return Ok(text);
        }
        let mut unknown =
            clap::Error::new(clap::error::ErrorKind::UnknownArgument).with_cmd(command);
        unknown.insert(
            clap::error::ContextKind::InvalidArg,
            clap::error::ContextValue::String(word.to_owned()),
        );
        Err(unknown)
    }
}

#[derive(Parser)]
pub(super) struct ScriptSearchArgs {
    // The first keyword is a value of its own: clap lets a single value start
    // with a hyphen and still reads the options after it, which it cannot do
    // for a value list.
    #[arg(
        help = "Keyword every script must contain",
        value_name = "KEYWORD",
        allow_hyphen_values = true,
        value_parser = SearchText
    )]
    pub(super) keyword: String,
    #[arg(
        help = "More keywords; words in one argument are keywords each",
        value_name = "KEYWORD"
    )]
    pub(super) more_keywords: Vec<String>,
    #[arg(help = "Maximum scripts", short, long, default_value_t = 25)]
    pub(super) limit: usize,
}

impl ScriptSearchArgs {
    pub(super) fn keywords(&self) -> Vec<&str> {
        std::iter::once(&self.keyword)
            .chain(&self.more_keywords)
            .map(String::as_str)
            .collect()
    }
}

#[derive(Parser)]
pub(super) struct ScriptGrepArgs {
    #[arg(
        help = "Text to find; with -c alone every script is listed with its length",
        allow_hyphen_values = true,
        value_parser = SearchText,
        required_unless_present_any = ["count", "texts", "requires", "unrequired", "remotes", "unkept", "backdoors", "untranslated"]
    )]
    pub(super) query: Option<String>,
    #[arg(
        help = "Text to find, also one that reads like an option (-e --name); repeat to find any of several",
        short = 'e',
        long = "regexp",
        value_name = "TEXT",
        allow_hyphen_values = true
    )]
    pub(super) texts: Vec<String>,
    #[arg(
        help = "Print the lines that require this module, or those of a folder, given by its name, file or instance path, however the script writes the path",
        long,
        value_name = "MODULE",
        conflicts_with_all = ["query", "texts", "count", "functions", "body", "only_matching", "regex", "word", "offset", "context", "before_context", "after_context"]
    )]
    pub(super) requires: Option<String>,
    #[arg(
        help = "Find unused modules, those no script requires, and the scripts that pass on a folder of modules or require what a variable holds",
        long,
        conflicts_with_all = ["query", "texts", "requires", "count", "functions", "body", "only_matching", "regex", "word", "offset", "context", "before_context", "after_context"]
    )]
    pub(super) unrequired: bool,
    #[arg(
        help = "Print every remote event and function that clients can call: its server handler whole, also one connected by name or through the game's own network module, who fires it with what, and the functions of the game the handler calls",
        long,
        conflicts_with_all = ["query", "texts", "requires", "unrequired", "count", "functions", "body", "only_matching", "regex", "word", "offset", "context", "before_context", "after_context"]
    )]
    pub(super) remotes: bool,
    #[arg(
        help = "Find event connections that leak: made again and again inside a function and kept by nothing, on a signal that outlives it",
        long,
        conflicts_with_all = ["query", "texts", "requires", "unrequired", "remotes", "count", "functions", "body", "only_matching", "regex", "word", "offset", "context", "before_context", "after_context"]
    )]
    pub(super) unkept: bool,
    #[arg(
        help = "Print every text players read, of the UI, prompts and scripts, that no LocalizationTable has, as the Source its entry needs: what scripts put together with {names} in it",
        long,
        conflicts_with_all = ["query", "texts", "requires", "unrequired", "remotes", "unkept", "backdoors", "count", "functions", "body", "only_matching", "regex", "word", "offset", "context", "before_context", "after_context"]
    )]
    pub(super) untranslated: bool,
    #[arg(
        help = "Find what backdoors and viruses in free models are made of: code required by an id or a computed value, run from a text, pushed out of sight or spelled in codes, assets inserted by id, web requests; fixed ids for sale and of teleports come apart from it, the same script in many models comes once",
        long,
        conflicts_with_all = ["query", "texts", "requires", "unrequired", "remotes", "unkept", "count", "functions", "body", "only_matching", "regex", "word", "offset", "context", "before_context", "after_context"]
    )]
    pub(super) backdoors: bool,
    #[arg(
        short = 'n',
        short_aliases = ['F', 'r', 'H'],
        long = "line-number",
        aliases = ["fixed-strings", "fixed", "recursive"],
        hide = true,
        action = clap::ArgAction::Count,
        help = "Lines carry their numbers and the text is taken literally anyway"
    )]
    pub(super) _usual: u8,
    #[arg(
        help = "Script file, folder or instance to search, the same as --in; a word none of them goes by is another text to find",
        value_name = "PATH"
    )]
    pub(super) paths: Vec<String>,
    #[arg(help = "Ignore case", short = 'i', long, alias = "ignore-case")]
    pub(super) case_insensitive: bool,
    #[arg(
        help = "Read the query as a regular expression (one written so, as a|b, Data\\.Get or ^local, that matches nothing as text is read as one anyway)",
        short = 'E',
        long,
        alias = "extended-regexp"
    )]
    pub(super) regex: bool,
    #[arg(
        help = "Match whole words only: `-w spend` finds spend and not suspend",
        short = 'w',
        long = "word-regexp",
        alias = "word"
    )]
    pub(super) word: bool,
    #[arg(
        help = "Search only this script file or folder: a path under the project, the name of a script or folder (DataHandler, Ui), an instance path (ReplicatedStorage.Shared), a part of a script (DataHandler:Save, DataHandler:20-90) or a file pattern ('*.server.luau'); several as A,B or repeated",
        long = "in",
        aliases = ["include", "path"],
        value_name = "PATH"
    )]
    pub(super) scope: Vec<String>,
    #[arg(
        help = "Leave out matching lines that hold TEXT and scripts whose path holds it; repeatable",
        long,
        value_name = "TEXT",
        allow_hyphen_values = true
    )]
    pub(super) not: Vec<String>,
    #[arg(
        help = "Skip the first N matching lines, to read on after a limit",
        long,
        value_name = "N",
        conflicts_with_all = ["count", "functions", "body"]
    )]
    pub(super) offset: Option<usize>,
    #[arg(
        help = "Print each script's number of matching lines and its length instead of the lines",
        short = 'c',
        long,
        alias = "files-with-matches"
    )]
    pub(super) count: bool,
    #[arg(
        help = "Also print N lines before and after each matching line, as `LINE- text`",
        short = 'C',
        long,
        value_name = "N",
        conflicts_with_all = ["count", "functions", "body"]
    )]
    pub(super) context: Option<usize>,
    #[arg(
        help = "Also print N lines before each matching line, as `LINE- text`",
        short = 'B',
        long = "before-context",
        value_name = "N",
        conflicts_with_all = ["count", "functions", "body"]
    )]
    pub(super) before_context: Option<usize>,
    #[arg(
        help = "Also print N lines after each matching line, as `LINE- text`",
        short = 'A',
        long = "after-context",
        value_name = "N",
        conflicts_with_all = ["count", "functions", "body"]
    )]
    pub(super) after_context: Option<usize>,
    #[arg(
        help = "Print only the parts of each line that match, each as its own `LINE: match` row",
        short = 'o',
        long = "only-matching",
        conflicts_with_all = ["count", "functions", "body", "context", "before_context", "after_context"]
    )]
    pub(super) only_matching: bool,
    #[arg(
        help = "Print each function or top-level callback that holds a match once, whole, instead of its matching lines; one longer than 60 lines prints its matching lines with 3 lines around each unless its first line matches",
        long = "fn"
    )]
    pub(super) functions: bool,
    #[arg(
        help = "Print each enclosing function whole without the 60-line excerpt cutoff, up to --limit lines (default 200)",
        long = "body"
    )]
    pub(super) body: bool,
    #[arg(
        help = "Maximum matching lines, the best first (default 50, shared among the scripts, or 20 where more than 50 scripts have some), scripts with --count, or source lines with --fn/--body (default 200)",
        short,
        long,
        alias = "max"
    )]
    pub(super) limit: Option<usize>,
}

#[derive(Parser)]
pub(super) struct ScriptReadArgs {
    #[arg(
        help = "Script file, instance path (ServerScriptService.Main) or a script's name, alone or with its last folders (Main, Ui/Shop), with lines as FILE:A-B, FILE:A- or FILE:A, or functions, constants and table keys as FILE:NAME,NAME; several are read in one call. Without either a script of 120 lines or more prints as its outline, and a folder as the names of its scripts",
        value_name = "TARGET",
        required = true
    )]
    pub(super) targets: Vec<String>,
    #[arg(help = "First line to read of a target without lines", long)]
    pub(super) start_line: Option<usize>,
    #[arg(help = "Last line to read of a target without lines", long)]
    pub(super) end_line: Option<usize>,
    #[arg(
        help = "List what the script has instead of the source: one `FIRST-LAST name(params)` line per function, nested ones indented, and the same for top-level callbacks, big tables and their keys; a target with lines prints its outline, then those lines",
        long,
        conflicts_with_all = ["start_line", "end_line", "functions"]
    )]
    pub(super) outline: bool,
    #[arg(
        help = "Print a script of 120 lines or more whole instead of as its outline",
        long,
        conflicts_with_all = ["outline", "functions"]
    )]
    pub(super) all: bool,
    #[arg(
        help = "Print only this function, callback or table key, by its outline name or the end of it; repeatable",
        long = "fn",
        value_name = "NAME",
        conflicts_with_all = ["start_line", "end_line"]
    )]
    pub(super) functions: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, serde::Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SavesMode {
    Copy,
    Fresh,
    Real,
}

const SAVES_HELP: &str = "Data stores and memory stores the test changes: `copy` reads the real saves and keeps every change in a throwaway copy, which later starts go on with; `fresh` starts that copy over from the real saves; `real` changes the real saves, the default. A restart keeps the choice";
const NET_HELP: &str = "Delay, jitter and loss of every client of this test, loading included: a preset of `rbx net presets`, or off. Studio's own values return when Play ends";
const PF_HELP: &str = "Every player of this test works as slowly as this phone, or so many times slower than this computer, from its join on: a device of `rbx pf ls`, or 4x. Each gets a process of its own; `rbx pf use NAME -p 1` changes one that runs";
const SEED_HELP: &str = "Put this save into the copy after the last session ended and before this one starts; {id} is the user id of the first player, null takes the key away. Starts with --saves copy unless fresh is given";
const WITH_HELP: &str = "Run other scripts in this session alone: those of a folder laid out like the project (a copy of the project runs its scripts and none it lacks), or one, as in Shop=try/Shop.luau; Shop= goes without it. The project, Studio's Edit window and whoever works in them keep theirs, and the next start has the project's again. Repeatable";
const RANDOM_HELP: &str = "Have the game's scripts draw the same random numbers in every session started with this seed, whatever Random.new(), math.random and seeds from the clock gave them; the answer names the lines that still differ";
const BLOCK_HTTP_HELP: &str = "With --saves copy or fresh: start a game that can send data to other sites, and let those requests fail";

#[derive(Parser)]
pub(super) struct StartStopPlayArgs {
    #[arg(long, hide = true, requires = "stop")]
    pub(crate) owned_launch: Option<String>,
    #[arg(
        long,
        help = "End a Play that the user started in Studio, when they asked for that"
    )]
    pub(crate) users_play: bool,
    #[command(flatten)]
    pub(crate) fixture: FixtureArgs,
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
    #[arg(help = "Start a session", short, long)]
    pub(super) start: bool,
    #[arg(help = "Stop the session", short = 'x', long)]
    pub(super) stop: bool,
    #[arg(
        help = "Stop the running session, then start it again as the last start was: its players and mode, --until and the other waits, --setup, --at, --device, --net and --saves. A part given anew replaces that part; --plain drops them all but players and mode",
        short,
        long,
        conflicts_with = "stop"
    )]
    pub(super) restart: bool,
    #[arg(
        help = "Launch a server and N clients, or for 1 ordinary Play; with --leave the player: 2 or Player2",
        short,
        long,
        alias = "clients",
        short_alias = 'n',
        value_name = "N",
        value_parser = players_argument
    )]
    pub(super) players: Option<u32>,
    #[arg(
        help = "Add N clients to the running multi-client test",
        long,
        value_name = "N",
        value_parser = clap::value_parser!(u32).range(1..),
        conflicts_with_all = ["start", "stop", "restart", "players", "mode", "until", "leave"]
    )]
    pub(super) add_players: Option<u32>,
    #[arg(
        help = "Kick play client -p N's player from the server and close its window; the rest keep running",
        long,
        conflicts_with_all = ["start", "stop", "restart", "mode", "until"]
    )]
    pub(super) leave: bool,
    #[arg(help = "Session kind", long, value_name = "play|run|server")]
    pub(super) mode: Option<String>,
    #[arg(
        help = SAVES_HELP,
        long,
        value_name = "copy|fresh|real",
        hide_possible_values = true,
        conflicts_with_all = ["stop", "add_players", "leave", "kill_orphans"]
    )]
    pub(super) saves: Option<SavesMode>,
    #[arg(
        help = SEED_HELP,
        long,
        value_name = "STORE/KEY=JSON",
        value_parser = seed_argument,
        conflicts_with_all = ["stop", "add_players", "leave", "kill_orphans"]
    )]
    pub(super) seed: Vec<Seed>,
    #[arg(
        help = WITH_HELP,
        long,
        value_name = "FOLDER|SCRIPT=FILE",
        conflicts_with_all = ["stop", "add_players", "leave", "kill_orphans"]
    )]
    pub(super) with: Vec<String>,
    #[arg(
        help = RANDOM_HELP,
        long,
        value_name = "SEED",
        conflicts_with_all = ["stop", "add_players", "leave", "kill_orphans"]
    )]
    pub(super) random: Option<u32>,
    #[arg(skip)]
    pub(super) trial: Option<crate::studio::automation::trial::Trial>,
    #[arg(help = BLOCK_HTTP_HELP, long)]
    pub(super) block_http: bool,
    #[arg(
        help = "Once the game's scripts raise an error, end this start and every later command in the session with exit code 1. They still answer. For scripts that do not read the errors; a restart keeps it, --plain drops it",
        long,
        conflicts_with_all = ["stop", "add_players", "leave", "kill_orphans"]
    )]
    pub(super) fail_on_errors: bool,
    #[arg(
        help = NET_HELP,
        long,
        value_name = "PRESET",
        conflicts_with_all = ["stop", "add_players", "leave", "kill_orphans"]
    )]
    pub(super) net: Option<Preset>,
    #[arg(
        help = PF_HELP,
        long,
        value_name = "DEVICE|4x",
        value_parser = crate::studio::automation::network::slower_argument,
        conflicts_with_all = ["stop", "add_players", "leave", "kill_orphans"]
    )]
    pub(super) pf: Option<f64>,
    #[arg(
        help = "After starting, wait until this Luau expression is true on the server, or on the client when it reads PlayerGui or LocalPlayer or is written in paths (Shop.Window, 'Shop.Title.Text~=\"\"')",
        long,
        value_name = "LUAU",
        value_parser = condition_argument,
        allow_hyphen_values = true,
        conflicts_with = "stop"
    )]
    pub(super) until: Option<String>,
    #[arg(
        help = "After starting (and --until), wait until this Luau expression is true on the first client; the result carries `clientUntil` and `clientUntilSeconds`",
        long,
        value_name = "LUAU",
        value_parser = condition_argument,
        allow_hyphen_values = true,
        conflicts_with_all = ["stop", "add_players", "leave", "kill_orphans"]
    )]
    pub(super) client_until: Option<String>,
    #[arg(
        help = "After starting (and --until, --client-until), wait until a server or client console line contains this text; the result's `untilConsole` names the side and the seconds it took",
        long,
        value_name = "TEXT",
        allow_hyphen_values = true,
        conflicts_with = "stop"
    )]
    pub(super) until_console: Option<String>,
    #[arg(
        help = "Seconds to wait for --until, --client-until and --until-console, up to 3600; --result and --client-result may run for what is left of it (10 at least)",
        short = 't',
        long,
        default_value_t = crate::studio::automation::DEFAULT_UNTIL_SECONDS,
        value_parser = run_limit_argument
    )]
    pub(super) until_timeout: f64,
    #[arg(
        help = "Once the waits hold or one ends unmet, evaluate this Luau expression (or chunk) once on the server and return it as `result`, tables included; typed after --client-result it runs after it",
        long,
        visible_alias = "server",
        value_name = "LUAU",
        allow_hyphen_values = true,
        conflicts_with = "stop"
    )]
    pub(super) result: Option<Chunk>,
    #[arg(
        help = "Once the waits hold or one ends unmet, evaluate this Luau expression (or chunk) once on the first client and return it as `clientResult`",
        long,
        visible_alias = "client",
        value_name = "LUAU",
        allow_hyphen_values = true,
        conflicts_with = "stop"
    )]
    pub(super) client_result: Option<Chunk>,
    #[arg(
        help = "Return as soon as the session runs. Without this a start waits until every player has joined, stands in the game and has leaderstats, tools, attributes and UI, for up to 10 s, and no loading screen is in front, for up to 30 s; one whose game spawns nobody by itself is not waited for",
        long,
        conflicts_with_all = ["until", "stop", "kill_orphans"]
    )]
    pub(super) no_ready: bool,
    #[arg(
        help = "Record the join of ordinary Play from its launch on and return as `join` what the player waited for: the phases until the game is ready (--until, --client-until, or what a start waits for by itself), scripts that waited and in which call, frames that froze, assets",
        long,
        conflicts_with_all = ["no_ready", "stop", "add_players", "leave", "kill_orphans"]
    )]
    pub(super) join: bool,
    #[arg(
        help = "Start without the project's start condition and without what a restart repeats",
        long,
        conflicts_with_all = ["stop", "kill_orphans", "add_players", "leave"]
    )]
    pub(super) plain: bool,
    #[arg(
        help = "Once --until holds, keep it as the project's start condition (RENIUM/start.luau, committed, never synced): every later start and test waits for it first. Delete the file to drop it",
        long,
        requires = "until",
        conflicts_with = "plain"
    )]
    pub(super) remember: bool,
    #[arg(
        help = "Once the first player's character exists, stand it on this instance (a path such as Workspace.Lobby.SpawnPad) or at a position x,y,z, before --until; the result carries `at`, and a place he cannot get to fails the start",
        long,
        value_name = "PATH|X,Y,Z",
        conflicts_with_all = ["stop", "kill_orphans", "add_players", "leave"]
    )]
    pub(super) at: Option<String>,
    #[arg(
        help = "After the start (and --until) return the last N server console entries as `console`",
        long,
        value_name = "N",
        conflicts_with_all = ["stop", "kill_orphans"]
    )]
    pub(super) console: Option<u64>,
    #[arg(
        help = "Stop the session once the start, --until and --console are done; the result carries `stopped`",
        long,
        conflicts_with_all = ["stop", "kill_orphans"]
    )]
    pub(super) stop_after: bool,
    #[arg(
        help = "Always include console error sections before stopping Play (errors are already attached automatically when present)",
        long,
        conflicts_with_all = ["add_players", "leave", "kill_orphans"]
    )]
    pub(super) errors: bool,
    #[arg(
        help = "Simulate this device on every client of the session (off for none); a running test of yours switches live. Studio's own setting returns when Play ends",
        long,
        value_name = "DEVICE",
        conflicts_with_all = ["stop", "add_players", "leave", "kill_orphans"]
    )]
    pub(super) device: Option<String>,
    #[arg(
        help = "Orientation for --device: portrait, landscape, landscape-left, landscape-right, landscape-sensor, or sensor",
        long,
        requires = "device"
    )]
    pub(super) orientation: Option<String>,
    #[arg(
        help = "Scaling mode for --device: physical, actual, or fit",
        long = "scaling",
        alias = "scaling-mode",
        value_name = "MODE",
        requires = "device"
    )]
    pub(super) scaling_mode: Option<String>,
    #[arg(
        help = "Close Studio test server/client windows whose Edit window has exited (with --place: that place's only)",
        long,
        conflicts_with_all = ["start", "stop", "restart", "players", "add_players", "leave", "mode", "until"]
    )]
    pub(super) kill_orphans: bool,
    #[arg(
        num_args = 0.., value_name = "PATH", help = "Push only these scripts or paths before Play (no paths pushes all changes); a wait ends as soon as one of these scripts dies",
        long,
        conflicts_with_all = ["stop", "add_players", "leave", "kill_orphans"]
    )]
    pub(super) push: Option<Vec<PathBuf>>,
    #[arg(
        help = "Capture a screenshot once waits and result checks finish (before --stop-after); pass FILE.png only to keep it",
        long,
        value_name = "FILE.png",
        conflicts_with_all = ["stop", "add_players", "leave", "kill_orphans"]
    )]
    pub(super) shot: Option<Option<PathBuf>>,
    #[command(flatten)]
    pub(super) screen: ScreenReadArgs,
    #[arg(
        help = "Tell whether a session runs, and whether it is older than the place",
        long,
        hide = true
    )]
    pub(super) probe: bool,
    #[arg(skip)]
    pub(super) rejoin: Option<Chunk>,
    /// How long the start also waits until no loading screen hides the game.
    #[arg(skip)]
    pub(super) cover_seconds: u64,
    #[arg(skip)]
    pub(super) stop_on_failure: bool,
    #[arg(skip)]
    pub(super) session_device: Option<serde_json::Value>,
}

#[derive(Default, clap::Args)]
pub(crate) struct FixtureArgs {
    #[arg(
        long,
        value_name = "FILE",
        help = "Play fixture JSON with ready, setup, teardown and verify Luau"
    )]
    pub(crate) fixture: Option<PathBuf>,
    #[arg(
        long,
        value_name = "LUAU",
        help = "Run on the Play server before conditions and checks",
        conflicts_with = "fixture"
    )]
    pub(crate) setup: Option<String>,
    #[arg(
        long,
        value_name = "LUAU",
        help = "Run on the Play server after checks, even on failure",
        conflicts_with = "fixture"
    )]
    pub(crate) teardown: Option<String>,
}

#[derive(Parser)]
pub(crate) struct DoArgs {
    #[arg(
        help = "Checks to run in this order, each followed by the values it takes: buy item=Dog price=50",
        value_name = "NAME [VALUE=X]"
    )]
    pub(crate) names: Vec<String>,
    #[arg(
        help = "Take what they answer now as the right result",
        long,
        requires = "names"
    )]
    pub(crate) accept: bool,
    #[arg(
        help = "Keep the commands on stdin, one to a line, as the check NAME once they pass; `buy item=Dog: TEXT` fills {item} in them",
        long,
        value_name = "NAME: WHAT IT PROVES",
        conflicts_with = "names"
    )]
    pub(crate) keep: Option<String>,
    #[arg(
        help = "Run them on other scripts than the project's, as `rbx play --with` does, before a change goes in: a folder laid out like the project, or one script, as in Shop=try/Shop.luau. What the checks keep stays as it is. Repeatable",
        long,
        value_name = "FOLDER|SCRIPT=FILE",
        requires = "names",
        conflicts_with = "accept"
    )]
    pub(crate) with: Vec<String>,
}

#[derive(Parser)]
pub(super) struct TestPlayArgs {
    #[arg(
        long,
        num_args = 0..,
        value_name = "PATH",
        conflicts_with_all = ["fixture", "setup", "teardown", "push", "restart", "keep_open", "plain", "players", "mode", "saves", "seed", "random", "block_http", "net", "pf", "at", "until", "client_until", "until_console", "until_timeout", "result", "client_result", "rejoin", "shot", "read", "no_settle", "console", "device", "orientation", "scaling_mode", "wait_seconds", "ports"],
        help = "Run scripts on the project's files without Studio, as CI does: these files or folders, in `src` or not, `-` for one on stdin, or every NAME.spec.luau and NAME.test.luau of the project. --with has other scripts in place of the project's. They have describe, it and expect (TestEZ or Jest style), require the project's modules, read, make and move instances, cast rays, hear events and wait in no time; scripts asked for by name also tell what they print and return. Physics, animations and Roblox's web services need Studio, or a stand-in with fake(instance, {Member = value})"
    )]
    pub(super) offline: Option<Vec<PathBuf>>,
    #[command(flatten)]
    pub(crate) fixture: FixtureArgs,
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
    #[arg(num_args = 0.., value_name = "PATH", help = "Push only these scripts or paths before Play (no paths pushes all changes); a wait ends as soon as one of these scripts dies", long)]
    pub(super) push: Option<Vec<PathBuf>>,
    #[arg(
        help = "Restart if a session is already running (automatic with --push, unless -w waits for a turn)",
        short,
        long
    )]
    pub(super) restart: bool,
    #[arg(help = "Leave the Play session running after checks finish", long)]
    pub(super) keep_open: bool,
    #[arg(
        help = "Start without the project's start condition (RENIUM/start.luau)",
        long
    )]
    pub(super) plain: bool,
    #[arg(
        help = "Launch a server and N clients, or for 1 ordinary Play",
        short,
        long,
        alias = "clients",
        short_alias = 'n',
        value_name = "N",
        value_parser = players_argument
    )]
    pub(super) players: Option<u32>,
    #[arg(help = "Session kind", long, value_name = "play|run|server")]
    pub(super) mode: Option<String>,
    #[arg(
        help = SAVES_HELP,
        long,
        value_name = "copy|fresh|real",
        hide_possible_values = true
    )]
    pub(super) saves: Option<SavesMode>,
    #[arg(help = SEED_HELP, long, value_name = "STORE/KEY=JSON", value_parser = seed_argument)]
    pub(super) seed: Vec<Seed>,
    #[arg(help = WITH_HELP, long, value_name = "FOLDER|SCRIPT=FILE")]
    pub(super) with: Vec<String>,
    #[arg(help = RANDOM_HELP, long, value_name = "SEED")]
    pub(super) random: Option<u32>,
    #[arg(help = BLOCK_HTTP_HELP, long)]
    pub(super) block_http: bool,
    #[arg(help = NET_HELP, long, value_name = "PRESET")]
    pub(super) net: Option<Preset>,
    #[arg(help = PF_HELP, long, value_name = "DEVICE|4x", value_parser = crate::studio::automation::network::slower_argument)]
    pub(super) pf: Option<f64>,
    #[arg(
        help = "Stand the first player at this instance path or x,y,z before --until",
        long,
        value_name = "PATH|X,Y,Z"
    )]
    pub(super) at: Option<String>,
    #[arg(
        help = "Wait until this Luau expression is true on the server, or on the client when it reads PlayerGui or LocalPlayer or is written in paths (Shop.Window, 'Shop.Title.Text~=\"\"')",
        long,
        value_name = "LUAU",
        value_parser = condition_argument,
        allow_hyphen_values = true
    )]
    pub(super) until: Option<String>,
    #[arg(
        help = "Wait until this Luau expression is true on the first client",
        long,
        value_name = "LUAU",
        value_parser = condition_argument,
        allow_hyphen_values = true
    )]
    pub(super) client_until: Option<String>,
    #[arg(
        help = "Wait until a server or client console line contains this text",
        long,
        value_name = "TEXT",
        allow_hyphen_values = true
    )]
    pub(super) until_console: Option<String>,
    #[arg(
        help = "Seconds to wait for conditions and results, up to 3600",
        short = 't',
        long = "timeout",
        alias = "until-timeout",
        default_value_t = 120.0,
        value_parser = run_limit_argument
    )]
    pub(super) until_timeout: f64,
    #[arg(
        help = "Evaluate this Luau expression/chunk on the server once waits hold or one ends unmet; typed after --client it runs after it",
        long,
        visible_alias = "server",
        value_name = "LUAU",
        allow_hyphen_values = true
    )]
    pub(super) result: Option<Chunk>,
    #[arg(
        help = "Evaluate this Luau expression/chunk on the first client once waits hold or one ends unmet",
        long,
        visible_alias = "client",
        value_name = "LUAU",
        allow_hyphen_values = true
    )]
    pub(super) client_result: Option<Chunk>,
    #[arg(
        help = "After the checks end the session, so the game saves, start it again with the same players, saves and waits, and evaluate this on the server; the value comes back as rejoined",
        long,
        value_name = "LUAU",
        allow_hyphen_values = true
    )]
    pub(super) rejoin: Option<Chunk>,
    #[arg(
        help = "Capture a screenshot before stopping Play; pass FILE.png only to keep it",
        long,
        value_name = "FILE.png"
    )]
    pub(super) shot: Option<Option<PathBuf>>,
    #[command(flatten)]
    pub(super) screen: ScreenReadArgs,
    #[arg(help = "Return the last N console entries", long, value_name = "N")]
    pub(super) console: Option<u64>,
    #[arg(
        help = "Simulate this device for the test (off for none); Studio's own setting returns afterwards",
        long,
        value_name = "DEVICE"
    )]
    pub(super) device: Option<String>,
    #[arg(help = "Orientation for --device", long, requires = "device")]
    pub(super) orientation: Option<String>,
    #[arg(
        help = "Scaling mode for --device",
        long = "scaling",
        alias = "scaling-mode",
        value_name = "MODE",
        requires = "device"
    )]
    pub(super) scaling_mode: Option<String>,
}

impl TestPlayArgs {
    pub(super) fn into_play_args(self) -> StartStopPlayArgs {
        let restart = self.restart || self.push.is_some() && !self.bridge.waits_for_turn();
        StartStopPlayArgs {
            owned_launch: None,
            users_play: false,
            fixture: self.fixture,
            bridge: self.bridge,
            start: true,
            stop: false,
            restart,
            players: self.players,
            add_players: None,
            leave: false,
            mode: self.mode,
            saves: self.saves,
            seed: self.seed,
            with: self.with,
            random: self.random,
            trial: None,
            block_http: self.block_http,
            fail_on_errors: false,
            net: self.net,
            pf: self.pf,
            until: self.until,
            client_until: self.client_until,
            until_console: self.until_console,
            until_timeout: self.until_timeout,
            result: self.result,
            client_result: self.client_result,
            rejoin: self.rejoin,
            no_ready: false,
            join: false,
            plain: self.plain,
            remember: false,
            at: self.at,
            console: self.console,
            stop_after: !self.keep_open,
            errors: false,
            device: self.device,
            orientation: self.orientation,
            scaling_mode: self.scaling_mode,
            kill_orphans: false,
            push: self.push,
            shot: self.shot,
            screen: self.screen,
            probe: false,
            cover_seconds: 0,
            stop_on_failure: !self.keep_open,
            session_device: None,
        }
    }
}

#[derive(Parser)]
pub(super) struct ImportPathArgs {
    #[arg(help = "Script file or directory to import (not a place or model file)")]
    pub(super) source: PathBuf,
    #[arg(
        help = "Project path for a directory import",
        long,
        value_name = "PATH"
    )]
    pub(super) destination: Option<PathBuf>,
    #[arg(
        help = "Roblox path for a script import: Service.Parent.Name, or a JSON array",
        long,
        value_name = "PATH",
        conflicts_with = "destination"
    )]
    pub(super) path_json: Option<String>,
    #[arg(help = "Use this renium.project.jsonc", long)]
    pub(super) project: Option<PathBuf>,
    #[arg(
        help = "Project root directory",
        short = 'r',
        long,
        default_value = "."
    )]
    pub(super) project_root: PathBuf,
    #[arg(help = "Preview without writing", long)]
    pub(super) dry_run: bool,
    #[arg(help = "Push the imported files to Studio", long)]
    pub(super) push: bool,
    #[arg(
        long,
        requires = "push",
        help = "Allow individual saved-field writes if the bulk import reader fails its checks"
    )]
    pub(super) slow_import: bool,
}

#[derive(Parser)]
pub(super) struct CreateInstanceArgs {
    #[arg(help = "Service that receives the instance, or SERVICE.PATH of its parent")]
    pub(super) service: String,
    #[arg(help = "Parent path in the service (default: the service)")]
    pub(super) parent: Option<String>,
    #[arg(help = "Class name of the new instance", short, long, alias = "class")]
    pub(super) class_name: String,
    #[arg(help = "Name of the new instance", short, long)]
    pub(super) name: String,
    #[arg(
        help = "Parent settings ID or path",
        short = 'I',
        long = "parent",
        aliases = ["parent-settings-id", "parent-id"],
        value_name = "ID|PATH"
    )]
    pub(super) parent_settings_id: Option<String>,
    #[arg(
        help = "Project root directory",
        short = 'r',
        long,
        default_value = "."
    )]
    pub(super) project_root: PathBuf,
    #[arg(help = "Script source directory", short = 'd', long)]
    pub(super) src_root: Option<PathBuf>,
    #[arg(
        help = "Property, or attribute as @NAME=VALUE (repeatable)",
        short,
        long = "property",
        value_name = "NAME=VALUE"
    )]
    pub(super) properties: Vec<String>,
    #[arg(
        help = "Attribute (repeatable)",
        short,
        long = "attribute",
        value_name = "NAME=VALUE"
    )]
    pub(super) attributes: Vec<String>,
    #[arg(help = "Allow edits inside linked packages", long)]
    pub(super) override_packages: bool,
}

#[derive(Args)]
pub(super) struct ProjectInstanceArgs {
    #[arg(
        help = "Service that owns the target, SERVICE.PATH, a file, or a name or the end of a path only one instance has"
    )]
    pub(super) service: String,
    #[arg(help = "Target path in the service (Lobby.Door, Borders.Border[4])")]
    pub(super) target: Option<String>,
    #[arg(
        help = "Target settings ID or path",
        short = 'i',
        long,
        alias = "id",
        value_name = "ID|PATH"
    )]
    pub(super) settings_id: Option<String>,
    #[arg(
        help = "Project root directory",
        short = 'r',
        long,
        default_value = "."
    )]
    pub(super) project_root: PathBuf,
}

/// Where `cp` and `mv` put an instance.
#[derive(Args, Default)]
pub(super) struct DestinationArgs {
    #[arg(
        help = "Parent settings ID or path, also in another service (ReplicatedStorage.Models); folders the path lacks are made; a copy goes beside the original without it",
        short = 'I',
        long = "parent",
        aliases = ["parent-settings-id", "parent-id"],
        value_name = "ID|PATH"
    )]
    pub(super) parent_settings_id: Option<String>,
    #[arg(
        help = "Service the parent is in",
        long = "to-service",
        value_name = "SERVICE"
    )]
    pub(super) to_service: Option<String>,
}

impl DestinationArgs {
    pub(super) fn is_given(&self) -> bool {
        self.parent_settings_id.is_some() || self.to_service.is_some()
    }
}

/// The name `rn` and `cp` give, as the last word or with `-n`.
#[derive(Args)]
pub(super) struct NewNameArgs {
    #[arg(
        help = "New name, the last word (a copy without one keeps its name, or is NAME Copy beside one of that name)",
        value_name = "NEW"
    )]
    pub(super) new_name: Option<String>,
    #[arg(
        help = "The new name as an option",
        short = 'n',
        long = "name",
        value_name = "NEW",
        conflicts_with = "new_name"
    )]
    pub(super) name: Option<String>,
}

#[derive(Parser)]
pub(super) struct CloneInstanceCommandArgs {
    #[command(flatten)]
    pub(super) target: ProjectInstanceArgs,
    #[command(flatten)]
    pub(super) name: NewNameArgs,
    #[command(flatten)]
    pub(super) destination: DestinationArgs,
    #[arg(help = "Allow edits inside linked packages", long)]
    pub(super) override_packages: bool,
    #[arg(
        help = "Push the copy to the open Studio place right away (scoped to it, no review); the result's `studio` and `verified` are its read-back",
        long
    )]
    pub(super) push: bool,
}

#[derive(Parser)]
pub(super) struct MoveInstanceArgs {
    #[command(flatten)]
    pub(super) target: ProjectInstanceArgs,
    #[arg(
        help = "More targets, then the new parent, which -I can name instead",
        value_name = "TARGET"
    )]
    pub(super) more: Vec<String>,
    #[arg(
        help = "Move every instance under the target (the whole service without one) that matches this query, written as for `rbx f --where`; what a match holds goes with it",
        long = "where",
        value_name = "QUERY"
    )]
    pub(super) where_query: Option<String>,
    #[command(flatten)]
    pub(super) destination: DestinationArgs,
    #[arg(help = "Script source directory", short = 'd', long)]
    pub(super) src_root: Option<PathBuf>,
    #[arg(help = "Allow edits inside linked packages", long)]
    pub(super) override_packages: bool,
    #[arg(
        help = "Push the moved instance to the open Studio place right away (scoped to it, no review)",
        long
    )]
    pub(super) push: bool,
}

#[derive(Parser)]
pub(super) struct RenameInstanceArgs {
    #[command(flatten)]
    pub(super) target: ProjectInstanceArgs,
    #[command(flatten)]
    pub(super) name: NewNameArgs,
    #[arg(
        help = "Rename every instance under the target that matches this query (written as for `rbx f --where`); needs --replace",
        long = "where",
        value_name = "QUERY",
        requires = "replace"
    )]
    pub(super) where_query: Option<String>,
    #[arg(
        help = "With --where: replace FROM with TO in each matching name (Glass Window_ turns Glass3 into Window_3)",
        long,
        num_args = 2,
        value_names = ["FROM", "TO"]
    )]
    pub(super) replace: Option<Vec<String>>,
    #[arg(help = "Script source directory", short = 'd', long)]
    pub(super) src_root: Option<PathBuf>,
    #[arg(help = "Allow edits inside linked packages", long)]
    pub(super) override_packages: bool,
    #[arg(
        help = "Push the renamed instance to the open Studio place right away (scoped to it, no review)",
        long
    )]
    pub(super) push: bool,
}

#[derive(Parser)]
pub(super) struct RemoveInstanceCommandArgs {
    #[command(flatten)]
    pub(super) target: ProjectInstanceArgs,
    #[arg(
        help = "More targets to remove in the same call",
        value_name = "TARGET"
    )]
    pub(super) more: Vec<String>,
    #[arg(
        help = "Remove every instance under the target (the whole service without one) that matches this query, written as for `rbx f --where`",
        long = "where",
        value_name = "QUERY"
    )]
    pub(super) where_query: Option<String>,
    #[arg(
        help = "Also destroy the removed instances in the open place at once (no review); the result's `studio` counts them",
        long
    )]
    pub(super) push: bool,
    #[arg(help = "Keep descendants", short = 'R', long)]
    pub(super) no_recursive: bool,
    #[arg(help = "Allow edits inside linked packages", long)]
    pub(super) override_packages: bool,
}

#[derive(Parser)]
pub(super) struct DesyncPackageLinkCommandArgs {
    #[command(flatten)]
    pub(super) target: ProjectInstanceArgs,
    #[arg(help = "Allow edits inside linked packages", long)]
    pub(super) override_packages: bool,
}

#[derive(Parser)]
pub(super) struct PackageActionArgs {
    #[arg(help = "Package root path; use a JSON string array when names contain dots")]
    pub(super) target: String,
    #[arg(
        long,
        value_delimiter = ',',
        help = "One-based ordinal for each path segment"
    )]
    pub(super) ords: Vec<usize>,
    #[arg(long, help = "Target Studio process when more than one is connected")]
    pub(super) pid: Option<u32>,
    #[arg(
        help = "Seconds to wait for the package operation, up to 600",
        long,
        default_value_t = 120.0
    )]
    pub(super) timeout: f64,
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
}

#[derive(Parser)]
pub(super) struct ImportModelCommandArgs {
    #[arg(help = "Service that receives the model, or SERVICE.PATH of its parent")]
    pub(super) service: String,
    #[arg(help = "Parent path in the service (default: the service)")]
    pub(super) parent: Option<String>,
    #[arg(
        help = "Parent settings ID or path",
        short = 'I',
        long = "parent",
        aliases = ["parent-settings-id", "parent-id"],
        value_name = "ID|PATH"
    )]
    pub(super) parent_settings_id: Option<String>,
    #[arg(
        help = "Model file to import; an HTML page to build as Roblox UI, a ScreenGui named after the file; or a CSV file with the columns Source,de,pt-br to put into the LocalizationTable named after it",
        short,
        long,
        value_name = "PATH"
    )]
    pub(super) model: PathBuf,
    #[arg(
        help = "Project root directory",
        short = 'r',
        long,
        default_value = "."
    )]
    pub(super) project_root: PathBuf,
    #[arg(
        help = "Push the imported instances to the open Studio place right away, no review",
        long
    )]
    pub(super) push: bool,
    #[arg(help = "Allow edits inside linked packages", long)]
    pub(super) override_packages: bool,
}

#[derive(Parser)]
pub(super) struct ExportModelCommandArgs {
    #[command(flatten)]
    pub(super) target: ProjectInstanceArgs,
    #[arg(
        help = "Model file to write, or a CSV file for a LocalizationTable",
        short,
        long,
        value_name = "PATH"
    )]
    pub(super) output: PathBuf,
    #[arg(help = "Output format", long, value_name = "rbxm|rbxmx")]
    pub(super) format: Option<String>,
    #[arg(
        help = "Take the instance from the server of the test that runs, with what its scripts made; whole Workspace too. `rbx test --offline` loads the file with model(\"map.rbxm\")",
        long,
        conflicts_with = "client"
    )]
    pub(super) server: bool,
    #[arg(help = "Take it from the first player's client of that test", long)]
    pub(super) client: bool,
}

#[derive(Parser)]
pub(super) struct ListClientsArgs {
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
    #[arg(
        help = "Wait up to SECONDS for a connected Studio before listing (no shell loop needed)",
        long,
        value_name = "SECONDS"
    )]
    pub(super) wait: Option<f64>,
}

#[derive(Parser)]
pub(super) struct EditorReviewDecisionArgs {
    #[arg(default_value = "apply", value_parser = ["apply", "skip"])]
    pub(super) decision: String,
    #[arg(help = "Review to decide", short = 'i', long)]
    pub(super) review_id: Option<String>,
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
}

#[derive(Parser)]
pub(super) struct PressArgs {
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
    #[arg(
        help = "GUI path from ui",
        value_name = "GUI_PATH",
        required_unless_present = "id"
    )]
    pub(super) path: Option<String>,
    #[arg(help = "GUI element ID from ui", short, long)]
    pub(super) id: Option<String>,
    #[arg(
        help = "Play client by name, index or runtimeId",
        short,
        long,
        value_name = "NAME|N"
    )]
    pub(super) player: Option<String>,
    #[arg(help = "Right-click", long)]
    pub(super) right: bool,
    #[arg(help = "Click a world part path instead of a GUI element", long)]
    pub(super) world: bool,
    #[arg(
        help = "Milliseconds to hold the button",
        long,
        alias = "hold-ms",
        value_name = "MS",
        default_value_t = 30
    )]
    pub(super) hold: u64,
}

#[derive(Parser)]
pub(super) struct UiArgs {
    #[arg(
        help = "UI to print with everything below it and the values that differ from the defaults: Shop (in StarterGui) or ReplicatedStorage.Card from the project files, and with -p or --include from the running client, where PlayerGui is all of it",
        value_name = "TARGET",
        num_args = 0..=2
    )]
    pub(super) target: Vec<String>,
    #[command(flatten)]
    pub(super) project: ProjectSourceArgs,
    #[arg(
        help = "Levels below TARGET",
        long,
        value_name = "N",
        default_value_t = usize::MAX,
        hide_default_value = true
    )]
    pub(super) depth: usize,
    #[arg(
        help = "More of the running client: visibility, layout, canvas, overlaps; screen names an open menu, the button that closes it and a hidden HUD",
        long,
        value_name = "FIELDS",
        value_delimiter = ','
    )]
    pub(super) include: Vec<String>,
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
    #[arg(
        help = "Play client by name, index or runtimeId",
        short,
        long,
        value_name = "NAME|N"
    )]
    pub(super) player: Option<String>,
    #[arg(help = "Maximum elements", short, long, default_value_t = 200)]
    pub(super) limit: usize,
    #[arg(help = "Include off-screen elements", long, alias = "all")]
    pub(super) include_offscreen: bool,
}

impl UiArgs {
    pub(super) fn path(&self) -> Option<String> {
        let known = |name: &str| name == "PlayerGui" || DEFAULT_SYNC_SERVICES.contains(&name);
        let below = leading_service(self.target.first()?, known).is_some();
        Some(self.target.join(if below { "." } else { " " }))
    }
}

#[derive(Parser)]
pub(super) struct SetupArgs {
    #[arg(
        help = "Install the Studio plugin from this .rbxm file instead of downloading",
        long,
        value_name = "PATH"
    )]
    pub(super) file: Option<String>,
    #[arg(
        help = "Roblox Plugins directory override (default: the local Studio Plugins folder)",
        long
    )]
    pub(super) dir: Option<String>,
    #[arg(help = "Change nothing; print where the plugin would go", long)]
    pub(super) dry_run: bool,
    #[arg(help = "Report the installation state", long)]
    pub(super) status: bool,
    #[arg(
        help = "Install the Studio plugin and the notes for agents again (PATH stays as the installer set it)",
        long,
        alias = "reinstall"
    )]
    pub(super) repair: bool,
    #[arg(help = "Remove the installation", long)]
    pub(super) uninstall: bool,
    #[arg(long, hide = true)]
    pub(super) plugin_only: bool,
}

#[derive(Parser)]
pub(super) struct TypeArgs {
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
    #[arg(help = "Text to type", allow_hyphen_values = true)]
    pub(super) text: String,
    #[arg(help = "Text box path from ui", long, value_name = "GUI_PATH")]
    pub(super) path: Option<String>,
    #[arg(
        help = "Play client by name, index or runtimeId",
        short,
        long,
        value_name = "NAME|N"
    )]
    pub(super) player: Option<String>,
    #[arg(help = "Press Enter after typing", long)]
    pub(super) enter: bool,
}

#[derive(Default, clap::Args)]
pub(crate) struct ScreenReadArgs {
    #[arg(
        help = "Read these on the client once its screen is still and return them as read: Shop.Window (shown or why not, text, size, center), Shop.Title.Text, me@Coins",
        long,
        value_name = "PATH",
        num_args = 1..
    )]
    pub(crate) read: Vec<String>,
    #[arg(
        help = "Read and capture at once instead of first waiting, up to 1.5 s, for the screen to come to rest",
        long
    )]
    pub(crate) no_settle: bool,
}

#[derive(Parser)]
pub(crate) struct TurnArgs {
    #[arg(
        help = "A name of your own, which your commands carry as --turn; alone it waits at the place you have. Without it: who has Studio and who waits"
    )]
    pub(crate) name: Option<String>,
    #[arg(help = "How long you need Studio")]
    pub(crate) minutes: Option<f64>,
    #[arg(help = "What for, which the others see")]
    pub(crate) why: Vec<String>,
    #[arg(
        help = "Give Studio back, or leave the line; ends the Play you started in the turn",
        short = 'x',
        long,
        conflicts_with_all = ["minutes", "command", "copy", "keep"]
    )]
    pub(crate) end: bool,
    #[arg(
        help = "Work in a copy of the project that is this name's alone: beside other turns, in a Studio of its own where the memory allows it. Without minutes: make the copy, or bring what the project got into it",
        long
    )]
    pub(crate) copy: bool,
    #[arg(
        help = "With --copy: never borrow the project's Studio, to change Edit too and not only scripts",
        long,
        requires = "copy"
    )]
    pub(crate) own: bool,
    #[arg(
        help = "With --copy: a Studio with a window, also where further ones open without",
        long,
        requires = "copy",
        hide = true
    )]
    pub(crate) window: bool,
    #[arg(
        help = "Bring the changes of the copy into the project, merged with those of others",
        long,
        conflicts_with_all = ["minutes", "command", "copy"]
    )]
    pub(crate) keep: bool,
    #[arg(
        help = "Stop waiting after this long; the place in line stays yours for 2 hours",
        short,
        long,
        value_name = "SECONDS"
    )]
    pub(crate) wait: Option<f64>,
    #[arg(
        help = "Run this once it is your turn: its rbx commands belong to the turn, which ends with it",
        last = true,
        value_name = "COMMAND"
    )]
    pub(crate) command: Vec<std::ffi::OsString>,
}

#[derive(Parser)]
pub(super) struct WaitUntilArgs {
    #[arg(long, help = "End at the first expression error")]
    pub(super) strict: bool,
    #[arg(
        long,
        help = "Go on to the end even when an expression error cannot go away",
        conflicts_with = "strict"
    )]
    pub(super) tolerant: bool,
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
    #[arg(
        help = "What must become true: paths on a client's screen (Trade.Window, 'not Trade.Window', 'Trade.Ask.Text~=\"\" and me@Coins>=50', 'A|B'), a Luau expression (RoundService.State == \"Playing\": any module by its name), or a chunk that returns one; or a duration such as 30s, 500ms or 2m to wait that long",
        value_name = "LUAU_CONDITION",
        allow_hyphen_values = true,
        value_parser = condition_argument
    )]
    pub(super) condition: String,
    #[arg(
        help = "Play client by name, number or runtimeId; with --server the player that `me` is there",
        short,
        long,
        value_name = "NAME|N"
    )]
    pub(super) player: Option<String>,
    #[arg(help = "Evaluate on a play client", short, long)]
    pub(super) client: bool,
    #[arg(
        help = "Evaluate on the play server only (fails when no server runs), as Luau and never as a path on a screen; a condition on PlayerGui or LocalPlayer still runs on its client",
        long,
        conflicts_with = "client"
    )]
    pub(super) server: bool,
    #[arg(
        help = "Seconds before giving up, up to 3600",
        short,
        long,
        default_value_t = 60.0,
        value_parser = run_limit_argument
    )]
    pub(super) timeout: f64,
    #[arg(help = "Seconds between checks", long, default_value_t = 0.25)]
    pub(super) interval: f64,
    #[arg(
        help = "Once the condition holds or the wait ends unmet (readAt says so), evaluate this Luau expression (or chunk) once and return it as result, tables included",
        long,
        value_name = "LUAU",
        allow_hyphen_values = true
    )]
    pub(super) result: Option<String>,
    #[arg(
        long,
        value_name = "FILE.png",
        help = "Capture the selected client or Studio as soon as the condition holds or the wait ends unmet; pass FILE.png only to keep it"
    )]
    pub(super) shot: Option<Option<PathBuf>>,
    #[command(flatten)]
    pub(super) screen: ScreenReadArgs,
    /// The condition, not the caller, chose the client.
    #[arg(skip)]
    pub(super) client_chosen: bool,
    /// Seconds a longer wait has run before this slice of it.
    #[arg(skip)]
    pub(super) waited: f64,
    /// Seconds this slice of a longer wait polls.
    #[arg(skip)]
    pub(super) slice: Option<f64>,
    /// Scripts whose end ends the wait.
    #[arg(skip)]
    pub(super) pushed: crate::studio::automation::PushedScripts,
}

#[derive(Parser)]
pub(super) struct GotoArgs {
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
    #[arg(
        help = "Parts, models or positions (X,Y,Z, or X,Z for the ground there) to reach in this order; also what a thing is, such as '@Kind=lab', tag:Shop or \"name:Door* @Floor=2\"",
        value_name = "PART_PATH",
        required_unless_present = "pos"
    )]
    pub(super) targets: Vec<String>,
    #[arg(
        help = "A position to walk to after the others",
        long,
        value_name = "X,Y,Z|X,Z",
        allow_hyphen_values = true
    )]
    pub(super) pos: Vec<String>,
    #[arg(
        help = "Count a target as reached this many studs away [default: 4 for a character, 2 for something with a prompt, else on touch]",
        long,
        value_name = "STUDS"
    )]
    pub(super) near: Option<f64>,
    #[arg(
        help = "Something the character walks through, or `characters` for all of them",
        long,
        value_name = "PATH|characters"
    )]
    pub(super) through: Vec<String>,
    #[arg(
        help = "Play client by name, index or runtimeId",
        short,
        long,
        value_name = "NAME|N"
    )]
    pub(super) player: Option<String>,
    #[arg(
        help = "Teleport instead of walking: in front of the target, or on what is flat",
        long
    )]
    pub(super) tp: bool,
    #[arg(
        help = "Seconds before giving up, up to 3600",
        short,
        long,
        default_value_t = 300.0,
        value_parser = run_limit_argument
    )]
    pub(super) timeout: f64,
    #[arg(help = "Walk speed multiplier", long, default_value_t = 1.0)]
    pub(super) speed_multiplier: f64,
}

#[derive(Clone, Parser)]
pub(super) struct ShotArgs {
    #[arg(
        long,
        value_name = "PATH",
        help = "Show this closed screen or window, on a clone, for this capture only: of StarterGui in Edit, of the player in Play"
    )]
    pub(super) preview: Option<String>,
    #[arg(
        long,
        requires = "preview",
        help = "Set PATH.PROPERTY=VALUE on the clone, or PROPERTY=VALUE on the screen itself"
    )]
    pub(super) preview_set: Vec<String>,
    #[arg(
        long = "language",
        value_name = "de,ar",
        value_delimiter = ',',
        requires = "preview",
        help = "Show the screen in these languages too, with the texts of the place's LocalizationTables, and name what only looks wrong there; `long` is every text half as long again. The picture has the last one"
    )]
    pub(super) languages: Vec<String>,
    #[arg(
        long,
        value_name = "DESIGN",
        conflicts_with_all = ["look_at", "no_ui"],
        help = "Compare the screen with its design, an HTML file or a picture: names what is more than 2 px off and puts the design under the screen in the PNG"
    )]
    pub(super) like: Option<PathBuf>,
    #[arg(
        long,
        value_name = "GUI PATH|X,Y,WIDTH,HEIGHT",
        help = "Crop the picture to a GUI path, or to this part in its pixels or as shares of it (0.25,0,0.5,1)"
    )]
    pub(super) crop: Option<String>,
    #[arg(
        long,
        value_name = "WIDTHxHEIGHT",
        help = "Make a PNG of exactly this size from the middle of the picture: 1920x1080 for a thumbnail, 512x512 for an icon"
    )]
    pub(super) size: Option<String>,
    #[arg(long, help = "Draw a border around a GUI path")]
    pub(super) annotate: Option<String>,
    #[arg(
        help = "Look again from where this picture was taken and tell whether it still shows the same; the picture is then of what differs, before and after",
        long,
        value_name = "PNG",
        conflicts_with_all = ["preview", "like", "crop", "size", "annotate", "look_at", "no_ui", "lit"]
    )]
    pub(super) same_as: Option<PathBuf>,
    #[arg(long,value_name="SECONDS",num_args=0..=1,default_missing_value="5",help="Wait up to this long for visible images (default 5 seconds)")]
    pub(super) wait_assets: Option<f64>,
    #[arg(
        long,
        help = "Capture a running client at once instead of first waiting, up to 1.5 s, for its screen to come to rest"
    )]
    pub(super) no_settle: bool,
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
    #[arg(
        help = "PNG path to write; only to keep the image",
        short,
        long,
        value_name = "PATH"
    )]
    pub(super) output: Option<PathBuf>,
    #[arg(
        id = "png",
        help = "PNG path to write (positional alternative to -o)",
        value_name = "PATH",
        conflicts_with = "output"
    )]
    pub(super) path: Option<PathBuf>,
    #[arg(
        help = "Play client by name, index or runtimeId",
        short,
        long,
        value_name = "NAME|N"
    )]
    pub(super) player: Option<String>,
    #[arg(help = "Capture the 3D view of Studio (the Edit viewport; during Play, the play view)", long, conflicts_with_all = ["client", "player"])]
    pub(super) studio: bool,
    #[arg(help = "Capture a play client", long, conflicts_with = "studio")]
    pub(super) client: bool,
    #[arg(
        help = "Show these moments side by side, in ms from when the effect --look-at names is played or --run starts",
        long,
        value_name = "0,100,250,600",
        conflicts_with_all = ["preview", "like", "size", "annotate", "wait_assets"]
    )]
    pub(super) frames_ms: Option<String>,
    #[arg(
        help = "Luau to run in the client, or in Edit without Play, as --frames-ms starts to count",
        long,
        value_name = "LUAU",
        requires = "frames_ms",
        allow_hyphen_values = true
    )]
    pub(super) run: Option<String>,
    #[arg(
        help = "Show the picture at each of these graphics levels, 1 (weak device) to 21, side by side",
        long,
        value_name = "1,8,21",
        value_delimiter = ',',
        value_parser = clap::value_parser!(u8).range(1..=21),
        conflicts_with_all = ["frames_ms", "same_as", "like", "level"]
    )]
    pub(super) levels: Vec<u8>,
    #[arg(
        help = "Show the thing that --look-at names from eight sides in one picture, from below too, and name what is wrong with its shape: holes, faces drawn on the wrong side, faces in one plane, loose pieces. Of a folder all things are judged and six shown, from the one with this number on",
        long,
        value_name = "NUMBER",
        num_args = 0..=1,
        default_missing_value = "1",
        value_parser = clap::value_parser!(u32).range(1..),
        requires = "look_at",
        conflicts_with_all = ["from", "fov", "play", "preview", "like", "same_as", "size", "crop", "annotate", "frames_ms"]
    )]
    pub(super) around: Option<u32>,
    #[arg(
        help = "Show these places side by side, in a test with the player brought to each and back: a path, or what the place is, such as '@Kind=lab', tag:Shop or \"name:Room* @Floor=2\". Waits until it is loaded, shows a room from inside, and says which of them this game does not have. The same one twice is the next nearest",
        long,
        value_name = "PLACE",
        num_args = 1..,
        conflicts_with_all = ["look_at", "from", "around", "play", "preview", "like", "same_as", "size", "crop", "annotate", "frames_ms"]
    )]
    pub(super) visit: Vec<String>,
    #[arg(
        help = "Show the same in each of these states: Luau that makes it, run as `rbx l` does, with a name for its pictures: 'dark=workspace.Lamp.Enabled = false'. Each picture is taken once the view is still. Goes with --visit and --levels; the last state stays",
        long,
        value_name = "NAME=LUAU",
        num_args = 1..,
        conflicts_with_all = ["around", "play", "like", "same_as", "frames_ms"]
    )]
    pub(super) states: Vec<String>,
    /// The picture is taken once nothing changes but what always moves.
    #[arg(skip)]
    pub(super) still: bool,
    #[command(flatten)]
    pub(super) view: CameraArgs,
}

// Not a doc comment: clap would take it for the help of each command that
// flattens this.
#[derive(Args, Clone, Default, Debug, PartialEq, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub(super) struct CameraArgs {
    #[arg(
        help = "Fill the picture with this path or point, from a side where nothing is in front of it; of what is not in Workspace a copy is shown. X,Z is a player's eyes on the ground there",
        long,
        value_name = "PATH|X,Y,Z|X,Z",
        allow_hyphen_values = true
    )]
    pub(super) look_at: Option<String>,
    #[arg(
        help = "Look from here instead of the chosen side; X,Z is from a player's eyes on the ground there, `spawn` or a path from those of a player who stands on it, without --look-at the way it faces",
        long,
        alias = "camera-position",
        value_name = "X,Y,Z|X,Z|spawn|PATH",
        allow_hyphen_values = true
    )]
    pub(super) from: Option<String>,
    #[arg(
        help = "Field of view for --look-at and --from, 1 to 120 degrees",
        long,
        value_name = "DEGREES"
    )]
    pub(super) fov: Option<f64>,
    #[arg(
        help = "Show this animation on the rig --look-at names, as poses side by side or for `rs` as it runs, and judge its motion; a KeyframeSequence, a CurveAnimation, an Animation or an asset id, several at once to blend them",
        long,
        value_name = "ANIMATION",
        requires = "look_at"
    )]
    pub(super) play: Vec<String>,
    #[arg(
        help = "Hide the interface for the picture and put it back; in Edit --look-at does so by itself",
        long
    )]
    pub(super) no_ui: bool,
    #[arg(
        help = "Light a dark place for the picture and put its own light back",
        long
    )]
    pub(super) lit: bool,
    #[arg(
        help = "Draw it at this graphics level, 1 (weak device) to 21, and put the own one back",
        long,
        value_name = "1-21",
        value_parser = clap::value_parser!(u8).range(1..=21)
    )]
    pub(super) level: Option<u8>,
    /// The view leaves out the haze and fog of the place.
    #[arg(skip)]
    pub(super) clear: bool,
    /// The shape of the middle that is cut out of the picture.
    #[arg(skip)]
    #[serde(skip)]
    pub(super) aspect: Option<f64>,
    /// Nothing is cut out: the engine draws the picture in that shape.
    #[arg(skip)]
    #[serde(skip)]
    pub(super) whole: bool,
    /// The number of the first thing to show from all sides.
    #[arg(skip)]
    #[serde(skip)]
    pub(super) around: Option<u32>,
    /// The player is brought to what it looks at: of several to the one that
    /// has this number by its distance.
    #[arg(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) visit: Option<u32>,
}

#[derive(Parser)]
pub(super) struct RecordStartArgs {
    #[arg(
        help = "MP4 path to write; only to keep the video",
        short,
        long,
        value_name = "PATH"
    )]
    pub(super) output: Option<PathBuf>,
    #[arg(
        help = "Play client by name, index or runtimeId",
        short,
        long,
        value_name = "NAME|N"
    )]
    pub(super) player: Option<String>,
    #[arg(help = "Record the Studio Edit window", long, conflicts_with_all = ["client", "player"])]
    pub(super) studio: bool,
    #[arg(help = "Record a play client", long, conflicts_with = "studio")]
    pub(super) client: bool,
    #[arg(
        help = "Draw and record the view at this size, whatever its window has, at the graphics level that is set or --level names, or where Studio chooses it at the best: 4k, 1440p, 1080p, 1080x1920",
        long,
        value_name = "WxH"
    )]
    pub(super) size: Option<String>,
    #[arg(help = "Frames per second (1-60)", long, default_value_t = 60.0)]
    pub(super) fps: f64,
    #[arg(
        help = "Stop after this many seconds (1-3600): 60, or with --when 10 after it begins",
        long,
        value_name = "SECONDS",
        value_parser = film_seconds
    )]
    pub(super) max_seconds: Option<f64>,
    #[arg(
        help = "Begin when this holds, as for `rbx wait`: a path on the screen or Luau. `rbx re` then waits for it and for --max-seconds",
        long,
        value_name = "LUAU_CONDITION",
        allow_hyphen_values = true,
        value_parser = condition_argument
    )]
    pub(super) when: Option<String>,
    #[arg(
        help = "How long --when may take, up to 240 seconds, 120 unless given",
        long,
        value_name = "SECONDS",
        requires = "when"
    )]
    pub(super) timeout: Option<f64>,
    #[arg(help = "Video quality (0-100)", long, default_value_t = 80.0)]
    pub(super) quality: f32,
    #[arg(help = "Record video without audio", long)]
    pub(super) no_audio: bool,
    #[command(flatten)]
    pub(super) view: CameraArgs,
}

#[derive(Parser)]
pub(super) struct RecordEndArgs {
    #[arg(help = "Recording to stop")]
    pub(super) recording_id: Option<String>,
    #[arg(
        short = 'p',
        long = "player",
        hide = true,
        help = "Names no recording: the one that runs ends, and several are told apart by ID"
    )]
    pub(super) _player: Option<String>,
    /// Finish the video without generating its overview image.
    #[arg(
        help = "Skip the review image",
        long,
        conflicts_with_all = ["page", "frame", "frames", "at_ms", "at_game", "jumps", "crop"]
    )]
    pub(super) no_review: bool,
    #[command(flatten)]
    pub(super) review: ReviewSelection,
}

#[derive(Parser)]
pub(super) struct RecordReviewArgs {
    #[arg(
        help = "The MP4 to review, up to four to compare them side by side, or sounds: files, asset IDs, saved Sounds or what holds them (SoundService.SFX)",
        value_name = "FILE",
        required = true
    )]
    pub(super) files: Vec<String>,
    #[command(flatten)]
    pub(super) review: ReviewSelection,
}

#[derive(clap::Args, Default, PartialEq)]
pub(super) struct ReviewSelection {
    /// Show 12 consecutive frames (pages start at 1). Default: sampled overview.
    #[arg(help = "Render this page of 12 frames", long, conflicts_with = "frame", value_parser = clap::value_parser!(u32).range(1..))]
    pub(super) page: Option<u32>,
    /// Extract one full-resolution frame (frames start at 1).
    #[arg(help = "Render one frame at full size", long, value_parser = clap::value_parser!(u32).range(1..))]
    pub(super) frame: Option<u32>,
    #[arg(long,value_delimiter=',',conflicts_with_all=["page","frame","at_ms"],help="Contact sheet of these numbered frames, 12 on a sheet, up to 48")]
    pub(super) frames: Vec<u32>,
    #[arg(long,value_delimiter=',',conflicts_with_all=["page","frame"],help="Contact sheet at these elapsed milliseconds, 12 on a sheet, up to 48")]
    pub(super) at_ms: Vec<u64>,
    #[arg(long,value_delimiter=',',value_name="SECONDS",conflicts_with_all=["page","frame"],help="Contact sheet at these times of the game, as workspace:GetServerTimeNow() told them")]
    pub(super) at_game: Vec<f64>,
    /// What does not fit its neighbors: the largest on page 1.
    #[arg(long,value_name="PAGE",conflicts_with_all=["page","frame","frames","at_ms","at_game"],num_args=0..=1,default_missing_value="1",value_parser = clap::value_parser!(u32).range(1..),help="What changes at once, shows for a moment or moves in jerks, 8 on a page, the largest first: each before, at and after")]
    pub(super) jumps: Option<u32>,
    #[arg(
        long,
        value_name = "X,Y,WIDTH,HEIGHT",
        help = "Show only this part, as large as fits: in pixels of the film, or as shares of it (0.25,0,0.5,1)"
    )]
    pub(super) crop: Option<String>,
    #[arg(
        help = "PNG path to write; only to keep the image. With re a .mp4 path puts the film there",
        short,
        long
    )]
    pub(super) output: Option<PathBuf>,
}

#[derive(Parser)]
pub(crate) struct CollabArgs {
    #[command(subcommand)]
    pub(crate) action: CollabAction,
}

#[derive(Subcommand)]
pub(crate) enum CollabAction {
    #[command(about = "Share this project; prints the invite link")]
    Start {
        #[arg(
            help = "Use a relay instead of a direct tunnel; omit the URL to use the configured relay",
            long,
            num_args = 0..=1,
            default_missing_value = ""
        )]
        relay: Option<String>,
        #[arg(help = "Keep the room on this machine without a public tunnel", long)]
        local: bool,
        #[arg(help = "Display name shown to other participants", long)]
        name: Option<String>,
        #[arg(
            help = "Project folder to share (default: current project)",
            short,
            long
        )]
        root: Option<PathBuf>,
    },
    #[command(about = "Join a shared project from an invite link")]
    Join {
        #[arg(help = "Invite link from the host")]
        invite: String,
        #[arg(help = "Display name shown to other participants", long)]
        name: Option<String>,
        #[arg(
            help = "Folder that receives the shared project (created if missing)",
            short,
            long
        )]
        root: Option<PathBuf>,
    },
    #[command(about = "Leave the shared session")]
    Stop,
    #[command(about = "Show session state and participants")]
    Status,
    #[command(about = "Print the invite link")]
    Invite,
    #[command(about = "Deploy or choose the relay used by --relay")]
    Relay {
        #[command(subcommand)]
        action: CollabRelayAction,
    },
}

#[derive(Subcommand)]
pub(crate) enum CollabRelayAction {
    #[command(about = "Deploy the relay to your Cloudflare account and make it the default")]
    Deploy,
    #[command(about = "Use an already deployed relay by URL")]
    Set {
        #[arg(help = "Relay base URL, for example https://renium-relay.example.workers.dev")]
        url: String,
    },
    #[command(about = "Forget the configured relay")]
    Clear,
    #[command(about = "Show the configured relay")]
    Show,
}

#[derive(Parser)]
pub(crate) struct LiveStartArgs {
    #[command(flatten)]
    pub(crate) bridge: BridgeConnectionArgs,
    #[arg(
        long = "wait",
        value_name = "SECONDS",
        num_args = 0..=1,
        default_missing_value = "10",
        help = "After starting, wait up to SECONDS (default 10, at most 120) for the first comparison and watched file changes to finish syncing"
    )]
    pub(crate) settle_wait_seconds: Option<f64>,
    #[arg(help = "Include full change details", long)]
    pub(crate) details: bool,
    #[arg(
        help = "Resolve first-connection conflicts toward one side",
        long,
        value_name = "studio|editor"
    )]
    pub(crate) prefer: Option<String>,
    #[arg(
        help = "Decide one conflict by the id `rbx lst` shows (repeatable; files = editor)",
        long = "resolve",
        num_args = 1..,
        value_name = "ID=studio|editor",
        value_parser = crate::automation::reconcile::conflict_decision_argument
    )]
    pub(crate) resolve: Vec<String>,
    #[arg(
        help = "First-connection mode: reconcile applies the comparison, verify only reports differences (default: liveSync.initialSyncPriority)",
        long,
        value_name = "reconcile|verify"
    )]
    pub(crate) initial_sync_priority: Option<String>,
    #[arg(
        help = "Side that wins first-connection conflicts (default: liveSync.initialConflictPreference)",
        long,
        value_name = "none|studio|editor"
    )]
    pub(crate) initial_conflict_preference: Option<String>,
    #[arg(
        help = "In a Team Create place, move Live Sync here from the collaborator whose Renium runs it; theirs stops",
        long
    )]
    pub(crate) take_over: bool,
}

impl LiveStartArgs {
    /// Arguments for one Live Sync operation that takes no options.
    pub(crate) fn plain(bridge: BridgeConnectionArgs, details: bool) -> Self {
        Self {
            bridge,
            settle_wait_seconds: None,
            details,
            prefer: None,
            resolve: Vec::new(),
            initial_sync_priority: None,
            initial_conflict_preference: None,
            take_over: false,
        }
    }
}

#[derive(Parser)]
pub(super) struct StudioChangeStateArgs {
    #[command(flatten)]
    pub(super) start: LiveStartArgs,
    #[arg(
        help = "Services to track (comma-separated or repeated)",
        short,
        long,
        value_delimiter = ','
    )]
    pub(super) services: Vec<String>,
    #[arg(help = "Reset tracking state", long)]
    pub(super) reset: bool,
    #[arg(help = "Replace the tracked service set", long)]
    pub(super) replace_services: bool,
    #[arg(help = "Discard pending changes", long)]
    pub(super) clear_pending: bool,
    #[arg(help = "Report without starting tracking", long)]
    pub(super) no_start: bool,
    #[arg(help = "Stop tracking", long)]
    pub(super) stop: bool,
    #[arg(
        help = "Acknowledge changes through this sequence",
        long,
        value_name = "SEQ"
    )]
    pub(super) ack_seq: Option<u64>,
    #[arg(
        help = "Acknowledge runtime settings through this sequence",
        long,
        value_name = "SEQ"
    )]
    pub(super) ack_runtime_settings_seq: Option<u64>,
    #[arg(
        help = "Editor action IDs to acknowledge",
        long,
        value_name = "IDS",
        value_delimiter = ','
    )]
    pub(super) ack_actions: Vec<String>,
    #[arg(
        help = "Editor action results to acknowledge (JSON)",
        long,
        value_name = "JSON",
        default_value = "{}"
    )]
    pub(super) ack_action_results: String,
    #[arg(help = "Target this Studio runtime", long)]
    pub(super) runtime_id: Option<String>,
    #[arg(
        help = "Ignore Studio changes for this many seconds",
        long,
        value_name = "SECONDS"
    )]
    pub(super) suppress_seconds: Option<f64>,
    #[arg(
        help = "Wait up to this long for a change event",
        long = "event-wait-seconds",
        value_name = "SECONDS"
    )]
    pub(super) event_wait_seconds: Option<f64>,
    #[arg(help = "Bind tracking to the current project context", long)]
    pub(super) context_bound: bool,
    /// What the request does with the claim on Live Sync of the place.
    #[arg(skip)]
    pub(super) live_sync_lock: Option<&'static str>,
    /// Whether that claim holds Rojo's lock of the place too.
    #[arg(skip)]
    pub(super) shares_with_rojo: bool,
}

impl From<LiveStartArgs> for StudioChangeStateArgs {
    fn from(start: LiveStartArgs) -> Self {
        Self {
            start,
            services: Vec::new(),
            reset: false,
            replace_services: false,
            clear_pending: false,
            no_start: false,
            stop: false,
            ack_seq: None,
            ack_runtime_settings_seq: None,
            ack_actions: Vec::new(),
            ack_action_results: "{}".to_string(),
            runtime_id: None,
            suppress_seconds: None,
            event_wait_seconds: None,
            context_bound: false,
            live_sync_lock: None,
            shares_with_rojo: false,
        }
    }
}

#[derive(Parser)]
pub(crate) struct LiveStatusArgs {
    #[command(flatten)]
    pub(crate) bridge: BridgeConnectionArgs,
    #[arg(help = "Include full change details", long)]
    pub(crate) details: bool,
    #[arg(
        long = "wait",
        value_name = "SECONDS",
        num_args = 0..=1,
        default_missing_value = "10",
        help = "Wait up to SECONDS (default 10, at most 120) for watched file changes to finish syncing"
    )]
    pub(crate) settle_wait_seconds: Option<f64>,
    #[arg(skip)]
    pub(crate) initial_sync_priority: Option<String>,
    #[arg(skip)]
    pub(crate) initial_conflict_preference: Option<String>,
}

impl From<LiveStatusArgs> for StudioChangeStateArgs {
    fn from(args: LiveStatusArgs) -> Self {
        LiveStartArgs {
            settle_wait_seconds: args.settle_wait_seconds,
            initial_sync_priority: args.initial_sync_priority,
            initial_conflict_preference: args.initial_conflict_preference,
            ..LiveStartArgs::plain(args.bridge, args.details)
        }
        .into()
    }
}

#[derive(Parser)]
pub(crate) struct LiveControlArgs {
    #[command(flatten)]
    pub(crate) bridge: BridgeConnectionArgs,
    #[arg(help = "Include full change details", long)]
    pub(crate) details: bool,
}

impl From<LiveControlArgs> for StudioChangeStateArgs {
    fn from(args: LiveControlArgs) -> Self {
        LiveStartArgs::plain(args.bridge, args.details).into()
    }
}

#[derive(Parser)]
pub(crate) struct NativeProbeArgs {
    #[arg(
        long,
        required_unless_present_any = ["launch", "studio"],
        conflicts_with = "launch",
        help = "Studio process to probe"
    )]
    pub(crate) pid: Option<u32>,
    #[arg(
        long,
        value_name = "PATH",
        conflicts_with_all = ["pid", "launch", "title"],
        help = "Probe this Studio executable as a file, without starting it"
    )]
    pub(crate) studio: Option<PathBuf>,
    #[arg(
        long,
        requires = "file",
        help = "Launch this scratch Studio executable with the background launch guard"
    )]
    pub(crate) launch: Option<PathBuf>,
    #[arg(long, requires = "launch", help = "Scratch place for --launch")]
    pub(crate) file: Option<PathBuf>,
    #[arg(
        long,
        help = "On a Mac, its window title where Renium does not find it"
    )]
    pub(crate) title: Option<String>,
    #[arg(long, help = "Exit with failure if any operation is degraded")]
    pub(crate) require_native: bool,
}

#[derive(Parser)]
pub(crate) struct NativePatchArgs {
    #[command(subcommand)]
    pub(crate) command: NativePatchCommand,
}

#[derive(Subcommand)]
pub(crate) enum NativePatchCommand {
    #[command(about = "Show installed Studio versions and active per-Studio native patches")]
    Status,
    #[command(about = "List signed per-Studio patch releases from the patch manifest")]
    List(NativePatchListArgs),
    #[command(
        about = "Download and verify signed native patch(es) for installed or selected Studio versions"
    )]
    Update(NativePatchUpdateArgs),
    #[command(about = "Remove cached per-Studio native patch(es)")]
    Clear(NativePatchClearArgs),
}

#[derive(Parser)]
pub(crate) struct NativePatchListArgs {
    #[arg(
        long,
        help = "Override the signed studio-patches manifest URL or file path"
    )]
    pub(crate) manifest: Option<String>,
}

#[derive(Parser)]
pub(crate) struct NativePatchUpdateArgs {
    #[arg(
        long,
        value_name = "VERSION",
        help = "Specific Roblox Studio version to install (for example 0.749.0.7491426)"
    )]
    pub(crate) studio: Option<String>,
    #[arg(
        long,
        help = "Override the signed studio-patches manifest URL or file path"
    )]
    pub(crate) manifest: Option<String>,
}

#[derive(Parser)]
pub(crate) struct NativePatchClearArgs {
    #[arg(
        long,
        value_name = "VERSION",
        help = "Remove only the patch cached for this Studio version"
    )]
    pub(crate) studio: Option<String>,
}

#[derive(Parser)]
pub(crate) struct NativePackageArgs {
    #[arg(long)]
    pub(crate) pid: u32,
    #[arg(long, value_name = "Service.Root")]
    pub(crate) path: String,
    #[arg(long, value_name = "N")]
    pub(crate) version: i64,
    #[arg(long, value_name = "status|desync|restore")]
    pub(crate) action: String,
    #[arg(long, default_value_t = 20.0)]
    pub(crate) timeout_seconds: f64,
}

#[derive(Parser)]
pub(crate) struct ImportPlaceArgs {
    #[arg(help = "Place file to import (.rbxl or .rbxlx)", value_name = "PLACE")]
    pub(crate) input: PathBuf,
    #[arg(
        long,
        help = "Overwrite and delete even files that changed since the last import or sync (`rbx rev` brings them back)"
    )]
    pub(crate) replace_local: bool,
    #[arg(
        help = "Project root directory",
        short = 'r',
        long,
        alias = "root",
        value_name = "PATH",
        default_value = "."
    )]
    pub(crate) project_root: PathBuf,
    #[arg(
        help = "Script source directory",
        long,
        alias = "src",
        value_name = "PATH",
        default_value = "src"
    )]
    pub(crate) src_dir: PathBuf,
    #[arg(
        help = "Services to import (comma-separated or repeated)",
        short,
        long,
        value_delimiter = ','
    )]
    pub(crate) services: Vec<String>,
}

#[derive(Parser)]
pub(super) struct PullArgs {
    #[arg(
        long,
        help = "Replace even local edits, new files and deletions in the selected services with Studio's copy"
    )]
    pub(crate) replace_local: bool,
    #[arg(skip)]
    pub(crate) guard: Option<crate::snapshot::export::PullGuard>,
    #[arg(skip)]
    pub(crate) last_sync: Option<crate::snapshot::export::SyncedFiles>,
    /// The last sync with this Studio.
    #[arg(skip)]
    pub(crate) pair_state: Option<crate::automation::reconcile::LastSync>,
    #[arg(
        help = "Project root directory",
        short = 'r',
        long,
        alias = "root",
        value_name = "PATH",
        default_value = "."
    )]
    pub(super) project_root: PathBuf,
    #[arg(
        help = "Script source directory",
        long,
        alias = "src",
        value_name = "PATH",
        default_value = "src"
    )]
    pub(super) src_dir: PathBuf,
    #[arg(
        help = "Services to pull (comma-separated or repeated)",
        short,
        long,
        value_delimiter = ','
    )]
    pub(super) services: Vec<String>,
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
    #[arg(
        help = "Store every property, including defaults",
        long,
        alias = "all-props"
    )]
    pub(super) export_all_properties: bool,
    #[arg(help = "Hide timing output", short, long)]
    pub(super) quiet_timings: bool,
    /// The source root whose existing script files decide the names and forms
    /// of the imported scripts, when the import writes somewhere else.
    #[arg(skip)]
    pub(crate) layout_src_root: Option<PathBuf>,
}

#[derive(Clone, Parser)]
pub(super) struct PushEditorChangesArgs {
    #[command(flatten)]
    pub(super) project: ProjectSourceArgs,
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
    #[arg(
        help = "Files or directories to push; a script also by its unique name (HonkHandler), a service by its name",
        value_name = "PATH"
    )]
    pub(super) paths: Vec<PathBuf>,
    #[arg(
        help = "Push a service's store file (instances/NAME.renium), comma-separated or repeated",
        short = 's',
        long = "service",
        value_name = "SERVICE",
        value_delimiter = ','
    )]
    pub(crate) services: Vec<String>,
    #[arg(
        help = "Changed file path (repeatable)",
        short = 'p',
        long = "changed-path",
        alias = "path",
        value_name = "PATH"
    )]
    pub(super) changed_paths: Vec<PathBuf>,
    #[arg(
        help = "File listing changed paths",
        short = 'f',
        long = "changed-paths-file",
        alias = "paths-file",
        value_name = "PATH"
    )]
    pub(super) changed_paths_files: Vec<PathBuf>,
    #[arg(
        help = "Only push these settings IDs",
        value_parser = clap::builder::NonEmptyStringValueParser::new(),
        short = 'i',
        long = "target-settings-id",
        alias = "id"
    )]
    pub(super) target_settings_ids: Vec<String>,
    #[arg(
        help = "File listing target settings IDs",
        short = 'I',
        long = "target-settings-ids-file",
        alias = "ids-file",
        value_name = "PATH"
    )]
    pub(super) target_settings_id_files: Vec<PathBuf>,
    /// The delta planner names exactly the instances it compared; a user's
    /// `-i` names an instance whose subtree comes along.
    #[arg(skip)]
    pub(crate) exact_target_ids: bool,
    /// The classes that instances had before an edit gave them another, by
    /// which Studio's are found.
    #[arg(skip)]
    pub(crate) previous_class_names: std::collections::HashMap<String, String>,
    /// Stores and script paths the live reparent settles with the subtree.
    #[arg(skip)]
    pub(crate) moved_paths: Vec<PathBuf>,
    /// A user's `-i` narrows the named paths to those instances; the delta
    /// planner names changed paths and changed instances side by side, so
    /// every listed script file is pushed as well.
    #[arg(skip)]
    pub(crate) targets_extend_paths: bool,
    /// A staged push collects changes in a private copy that carries no link
    /// manifest and no place configuration; the planner names the authored
    /// project here so read-only link packages are still recognized and the
    /// review policy is the authored project's.
    #[arg(skip)]
    pub(crate) link_project_root: Option<PathBuf>,
    /// `rbx se` pushes nothing while Live Sync writes for the project: the
    /// session delivers the files, and the result says so.
    #[arg(skip)]
    pub(crate) defer_to_live_sync: bool,
    #[arg(
        help = "Only push these properties",
        short,
        long = "target-property",
        alias = "prop"
    )]
    pub(super) target_properties: Vec<String>,
    /// What an edit of a store gave which instances: Studio's take these
    /// values alone, and an instance Studio lacks comes whole.
    #[arg(skip)]
    pub(crate) edited_values: Vec<crate::editor::types::EditedValues>,
    #[arg(skip)]
    pub(crate) sent_edit: Option<crate::automation::reconcile::SentEdit>,
    /// Luau that reads what Studio holds once it has the push.
    #[arg(skip)]
    pub(crate) read_back: Option<String>,
    #[arg(
        help = "Create or update instances without deleting",
        short,
        long,
        alias = "upsert"
    )]
    pub(super) upsert_instances_only: bool,
    #[arg(
        help = "Verify pushed script sources (automatic on every script push)",
        long
    )]
    pub(super) verify_sources: bool,
    #[arg(
        help = "Compare the selected script sources with Studio and push nothing",
        long
    )]
    pub(super) verify: bool,
    #[arg(
        help = "Push the named script files without the syntax check, for a script that holds text other than Luau",
        long
    )]
    pub(crate) no_check: bool,
    #[arg(
        help = "Allow individual saved-field writes if the bulk import reader fails its checks",
        long
    )]
    pub(super) slow_import: bool,
    #[arg(
        help = "Make Studio hold exactly what the files hold: also undo Studio's own changes and delete content the files never had",
        long,
        conflicts_with = "upsert_instances_only"
    )]
    pub(crate) replace_studio: bool,
    #[arg(skip)]
    pub(crate) disable_service_reader: bool,
    #[arg(skip)]
    pub(crate) mutation_started: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    #[arg(skip)]
    pub(crate) saved_fields: Option<std::sync::Arc<crate::editor::types::PushSavedFields>>,
    #[arg(skip)]
    pub(crate) inline_release_tracking: Option<serde_json::Value>,
    /// Whether a push that compares whole services sends nothing but the files
    /// it names.
    #[arg(skip)]
    pub(crate) only_named: bool,
    /// Whether the push looks at some services alone and can look at all.
    #[arg(skip)]
    pub(crate) sees_part: bool,
    /// The script files, from the project's root, that were gone when the push
    /// had the stores follow them. One that is back is newer than the push.
    #[arg(skip)]
    pub(crate) gone: Vec<PathBuf>,
    /// What Studio is taken to have of the files that a command changed, which
    /// has it take that change alone.
    #[arg(skip)]
    pub(crate) merged_from: Option<std::sync::Arc<crate::editor::types::ReplacedFiles>>,
    /// What the last sync left in the files, for a push that must not
    /// overwrite what Studio changed since.
    #[arg(skip)]
    pub(crate) last_sync: Option<std::sync::Arc<PathMap<String>>>,
    #[arg(skip)]
    pub(crate) pair_state: Option<crate::automation::reconcile::LastSync>,
    #[arg(skip)]
    pub(crate) written_stores:
        Option<std::sync::Arc<std::sync::Mutex<Vec<crate::editor::types::StoreWrite>>>>,
    /// Is told what the push replaces.
    #[arg(skip)]
    pub(crate) replaced:
        Option<std::sync::Arc<std::sync::Mutex<crate::editor::types::ReplacedFiles>>>,
    /// Is told what the push of an edit finds in Studio.
    #[arg(skip)]
    pub(crate) found: Option<std::sync::Arc<std::sync::Mutex<crate::editor::types::FoundValues>>>,
    /// Is told what the push sends.
    #[arg(skip)]
    pub(crate) told: Option<std::sync::mpsc::Sender<crate::editor::types::SentParts>>,
    /// What the named files no longer give.
    #[arg(skip)]
    pub(crate) dropped: Option<std::sync::Arc<crate::automation::reconcile::ReconcilePushPlan>>,
    #[arg(skip)]
    pub(crate) lost_stores: Vec<PathBuf>,
    #[arg(
        help = "Skip the Studio review and protected property writes (prefer --yes)",
        long
    )]
    pub(super) no_review: bool,
    #[arg(
        help = "Apply a push of more than 5 changes at once instead of getting its change list back (`heldForReview`); new and edited scripts do not count",
        long,
        alias = "apply"
    )]
    pub(super) yes: bool,
    #[arg(skip)]
    pub(super) review_report: bool,
    #[arg(
        help = "Cache dir for renium-link git/wally sources, used when enforcing read-only link mirrors during a push. Overrides the manifest cacheDir",
        long,
        value_name = "PATH"
    )]
    pub(super) link_cache_dir: Option<PathBuf>,
    #[arg(
        help = "Permit a push to modify mirrors from read-only Renium link packages. Disabled by default so package protection remains the safe behavior",
        long
    )]
    pub(super) override_packages: bool,
}

impl PushEditorChangesArgs {
    /// Whether the push takes of the stores it names some instances or values
    /// alone.
    pub(crate) fn sends_parts_of_stores(&self) -> bool {
        !self.target_settings_ids.is_empty()
            || !self.target_properties.is_empty()
            || self.upsert_instances_only
    }

    /// Whether the push is of instances that somebody chose by their ids, not
    /// of what a command changed.
    pub(crate) fn chooses_by_id(&self) -> bool {
        self.sent_edit.is_none() && !self.target_settings_ids.is_empty()
    }

    pub(super) fn new(project: ProjectSourceArgs, bridge: BridgeConnectionArgs) -> Self {
        Self {
            project,
            bridge,
            paths: Vec::new(),
            services: Vec::new(),
            changed_paths: Vec::new(),
            changed_paths_files: Vec::new(),
            target_settings_ids: Vec::new(),
            target_settings_id_files: Vec::new(),
            exact_target_ids: false,
            previous_class_names: std::collections::HashMap::new(),
            moved_paths: Vec::new(),
            targets_extend_paths: false,
            link_project_root: None,
            defer_to_live_sync: false,
            target_properties: Vec::new(),
            edited_values: Vec::new(),
            sent_edit: None,
            read_back: None,
            upsert_instances_only: false,
            verify_sources: false,
            verify: false,
            no_check: false,
            slow_import: false,
            replace_studio: false,
            disable_service_reader: false,
            mutation_started: None,
            saved_fields: None,
            inline_release_tracking: None,
            only_named: false,
            sees_part: false,
            gone: Vec::new(),
            merged_from: None,
            last_sync: None,
            pair_state: None,
            written_stores: None,
            replaced: None,
            found: None,
            told: None,
            dropped: None,
            lost_stores: Vec::new(),
            no_review: false,
            yes: false,
            review_report: false,
            link_cache_dir: None,
            override_packages: false,
        }
    }
}

#[derive(Args)]
pub(super) struct EditorMutationArgs {
    #[command(flatten)]
    pub(super) project: ProjectSourceArgs,
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
    #[arg(
        help = "Target as SERVICE PATH or SERVICE.PATH, found in the project files",
        value_name = "TARGET",
        num_args = 0..=2
    )]
    pub(super) words: Vec<String>,
    #[arg(
        help = "Service that owns the target",
        short,
        long,
        default_value = "",
        hide_default_value = true
    )]
    pub(super) service: String,
    #[arg(
        help = "Target settings ID or path",
        short = 'i',
        long,
        alias = "id",
        value_name = "ID|PATH"
    )]
    pub(super) settings_id: Option<String>,
    #[arg(
        help = "Class name of the target",
        short,
        long,
        alias = "class",
        default_value = "",
        hide_default_value = true
    )]
    pub(super) class_name: String,
    #[arg(
        help = "Dotted path or JSON array, for a target that only Studio has",
        short,
        long,
        alias = "path",
        default_value = "[]"
    )]
    pub(super) path_segments_json: String,
    #[arg(
        help = "Sibling ordinals (JSON array) for duplicate names",
        short = 'o',
        long,
        alias = "ords",
        default_value = "[]"
    )]
    pub(super) path_ordinals_json: String,
    #[arg(help = "Allow edits inside linked packages", long)]
    pub(super) override_packages: bool,
}

#[derive(Parser)]
pub(super) struct ApplyEditorPropertyArgs {
    #[command(flatten)]
    pub(super) target: EditorMutationArgs,
    #[arg(
        help = "property or attribute",
        short = 'S',
        long,
        default_value = "property"
    )]
    pub(super) scope: String,
    #[arg(help = "Property or attribute name", short = 'n', long, alias = "prop")]
    pub(super) property: String,
    #[arg(
        help = "Value as JSON",
        short = 'j',
        long,
        alias = "value",
        allow_hyphen_values = true,
        required_unless_present = "source_file",
        conflicts_with = "source_file"
    )]
    pub(super) value_json: Option<String>,
    #[arg(help = "Read the value from this file", long, value_name = "PATH")]
    pub(super) source_file: Option<PathBuf>,
    #[arg(
        help = "Skip the Studio review and protected property writes (prefer --yes)",
        long
    )]
    pub(super) no_review: bool,
    #[arg(
        help = "Apply an edit above the change threshold at once instead of getting its change list back (`cfg get liveSync.changesThreshold`)",
        long,
        alias = "apply"
    )]
    pub(super) yes: bool,
    #[arg(skip)]
    pub(super) review_report: bool,
}

#[derive(Parser)]
pub(super) struct ApplyEditorDeleteArgs {
    #[command(flatten)]
    pub(super) target: EditorMutationArgs,
    #[arg(help = "Skip the Studio review", long)]
    pub(super) no_review: bool,
    #[arg(
        help = "Delete above the change threshold at once instead of getting the change list back (`cfg get liveSync.changesThreshold`)",
        long,
        alias = "apply"
    )]
    pub(super) yes: bool,
    #[arg(skip)]
    pub(super) review_report: bool,
}

#[derive(Parser)]
pub(super) struct EditorRevertArgs {
    #[arg(long,conflicts_with_all=["sync","preview","through","path","settings_id","service","apply_studio"],help="List what the history holds, newest first: the time, command and files of each entry")]
    pub(super) list: bool,
    #[arg(
        short,
        long,
        requires = "list",
        help = "Maximum history entries to list (default 20)"
    )]
    pub(super) limit: Option<NonZeroUsize>,
    #[arg(long,value_name="ID",conflicts_with_all=["sync","through","path","settings_id","service","apply_studio"],help="Check every undo from latest through ID without applying")]
    pub(super) preview: Option<String>,
    #[arg(long,value_name="ID",conflicts_with_all=["sync","path","settings_id","service"],help="Restore latest through ID as one guarded local change")]
    pub(super) through: Option<String>,
    #[arg(
        help = "Project root directory",
        long,
        value_name = "PATH",
        default_value = "."
    )]
    pub(super) project_root: PathBuf,
    #[arg(
        help = "Script source directory",
        long,
        value_name = "PATH",
        default_value = "src"
    )]
    pub(super) src_dir: PathBuf,
    #[arg(
        help = "Restore this script, by its path or name, as it was before the last command that changed it",
        long,
        value_name = "FILE"
    )]
    pub(super) path: Option<PathBuf>,
    #[arg(
        help = "Restore this instance as it was before the last command that changed it",
        long
    )]
    pub(super) settings_id: Option<String>,
    #[arg(
        help = "Undo the newest command that changed this service's instances or scripts",
        long
    )]
    pub(super) service: Option<String>,
    #[arg(help = "Undo a history entry with all it changed (with --path, one script of it): latest or an ID from --list", long, value_name = "ID|latest", conflicts_with_all = ["settings_id", "service"])]
    pub(super) sync: Option<String>,
    /// Include every restored path in sync undo output.
    #[arg(
        help = "List every restored path",
        long,
        requires = "sync",
        conflicts_with = "path"
    )]
    pub(super) details: bool,
    #[arg(help = "Also push the restored files to Studio", long)]
    pub(super) apply_studio: bool,
    #[arg(
        long,
        requires = "apply_studio",
        help = "Allow individual saved-field writes if the bulk import reader fails its checks"
    )]
    pub(super) slow_import: bool,
    #[arg(
        help = "Write the saved file content to stdout instead of restoring it",
        long,
        requires = "path",
        conflicts_with_all = ["apply_studio", "settings_id"]
    )]
    pub(super) print: bool,
    #[command(flatten)]
    pub(super) bridge: BridgeConnectionArgs,
}

#[derive(Args, Default, Clone)]
pub(super) struct BytecodeFileArgs {
    #[arg(
        help = "Service, SERVICE.PATH, a file, a name or the end of a path only one instance has, or a store file"
    )]
    pub(super) service_or_file: Option<String>,
    #[arg(
        help = "Store file instead of a service name",
        short = 'f',
        long,
        alias = "file",
        value_name = "PATH"
    )]
    pub(super) settings_file: Option<PathBuf>,
}

impl BytecodeFileArgs {
    pub(super) fn settings_file(settings_file: PathBuf) -> Self {
        Self {
            service_or_file: None,
            settings_file: Some(settings_file),
        }
    }
}

#[derive(Args, Clone)]
pub(super) struct BytecodeInstanceSelectorArgs {
    #[arg(
        help = "Target name or path (Lobby.Door, Borders.Border[4]); a name may hold dots and slashes"
    )]
    pub(super) target: Option<String>,
    #[arg(
        help = "Select by settings ID or path",
        short = 'i',
        long,
        alias = "id",
        value_name = "ID|PATH"
    )]
    pub(super) settings_id: Option<String>,
    #[arg(help = "Select by store index", short = 'x', long)]
    pub(super) index: Option<usize>,
    #[arg(help = "Select by exact name", short, long)]
    pub(super) name: Option<String>,
    #[arg(help = "Select by class name", short, long, alias = "class")]
    pub(super) class_name: Option<String>,
    #[arg(
        help = "Select by path, dotted or as a JSON string array; add --ords for duplicates",
        long = "path",
        aliases = ["path-json", "path-segments", "path-segments-json"]
    )]
    pub(super) path_segments_json: Option<String>,
    #[arg(
        help = "Sibling ordinals (JSON array) for duplicate names",
        long = "ords",
        alias = "path-ordinals",
        alias = "path-ordinals-json",
        default_value = "[]"
    )]
    pub(super) path_ordinals_json: String,
}

impl Default for BytecodeInstanceSelectorArgs {
    fn default() -> Self {
        Self {
            target: None,
            settings_id: None,
            index: None,
            name: None,
            class_name: None,
            path_segments_json: None,
            path_ordinals_json: "[]".to_string(),
        }
    }
}

impl BytecodeInstanceSelectorArgs {
    pub(super) fn by_settings_id(settings_id: Option<String>) -> Self {
        Self {
            settings_id,
            ..Default::default()
        }
    }
}

#[derive(Parser, Clone)]
pub(super) struct BytecodeGetPropertyArgs {
    #[arg(long, help = "Return available fields and list missing names")]
    pub(super) partial: bool,
    #[command(flatten)]
    pub(super) input: BytecodeFileArgs,
    #[command(flatten)]
    pub(super) selector: BytecodeInstanceSelectorArgs,
    #[arg(
        help = "Property or attribute name (repeatable, or A,B); also accepted after the target",
        short,
        long,
        alias = "prop"
    )]
    pub(super) property: Vec<String>,
    #[arg(
        help = "Property or attribute names, after the target; several print one object",
        value_name = "PROPERTY",
        num_args = 0..
    )]
    pub(super) property_after_target: Vec<String>,
    #[arg(
        help = "auto, property or attribute",
        short = 'S',
        long,
        default_value = "auto"
    )]
    pub(super) scope: String,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

#[derive(Parser, Clone)]
pub(super) struct BytecodeSetPropertyArgs {
    #[command(flatten)]
    pub(super) input: BytecodeFileArgs,
    #[command(flatten)]
    pub(super) selector: BytecodeInstanceSelectorArgs,
    #[arg(
        help = "More targets to set the same values on in this call",
        value_name = "TARGET"
    )]
    pub(super) more_targets: Vec<String>,
    #[arg(
        help = "Set the properties on every instance under the target (the whole service without one) that matches this query, written as for `rbx f --where` (Text=Buy is the whole text, Text=*Buy* a part of it)",
        long = "where",
        value_name = "QUERY"
    )]
    pub(super) where_query: Option<String>,
    #[arg(
        help = "NAME=VALUE (repeatable), or one NAME with a value flag; @NAME is an attribute, NAME.PART one part of a value (Position.Y=9), and NAME+=VALUE, -=, *= or /= change what each instance has (Position.Y+=2)",
        short,
        long,
        alias = "prop",
        value_name = "NAME=VALUE",
        required_unless_present = "ground"
    )]
    pub(super) property: Vec<String>,
    #[arg(
        help = "Set the targets down on what is below them, measured in Studio, or lift them out of the ground; what stands on them goes along. Of a folder or a map only what floats unlike its kind goes",
        long,
        conflicts_with = "property"
    )]
    pub(super) ground: bool,
    #[arg(
        help = "Push the edited instance to the open Studio place right away (scoped to it, no review)",
        long
    )]
    pub(super) push: bool,
    #[arg(
        long,
        requires = "push",
        help = "Allow individual saved-field writes if the bulk import reader fails its checks"
    )]
    pub(super) slow_import: bool,
    #[arg(
        short = 'j',
        long,
        alias = "value",
        alias = "json",
        help = "Value as JSON or text, or - to read it from stdin",
        allow_hyphen_values = true
    )]
    pub(super) value_json: Option<String>,
    #[arg(
        help = "String value",
        long = "str",
        alias = "value-str",
        allow_hyphen_values = true
    )]
    pub(super) value_str: Option<String>,
    #[arg(
        help = "Number value",
        long = "num",
        alias = "value-num",
        allow_negative_numbers = true
    )]
    pub(super) value_num: Option<f64>,
    #[arg(help = "Boolean value", long = "bool", alias = "value-bool")]
    pub(super) value_bool: Option<bool>,
    #[arg(help = "Remove the stored value", long = "null", alias = "value-null")]
    pub(super) value_null: bool,
    #[arg(
        help = "auto, property or attribute",
        short = 'S',
        long,
        default_value = "auto"
    )]
    pub(super) scope: String,
    #[arg(help = "Allow edits inside linked packages", long)]
    pub(super) override_packages: bool,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

#[derive(Parser)]
pub(super) struct BytecodeApplyPropertyBatchArgs {
    #[arg(
        help = "Project root directory",
        long,
        value_name = "PATH",
        default_value = "."
    )]
    pub(super) project_root: PathBuf,
    #[arg(help = "Property batch JSON file", long, value_name = "PATH")]
    pub(super) input: PathBuf,
    #[arg(
        help = "Direction recorded for the batch",
        long,
        default_value = "studio-to-files"
    )]
    pub(super) direction: String,
    #[arg(help = "Allow edits inside linked packages", long)]
    pub(super) override_packages: bool,
}

#[derive(Parser)]
pub(super) struct BytecodeSetSourceArgs {
    #[command(flatten)]
    pub(super) input: BytecodeFileArgs,
    #[arg(help = "Service that owns the script", short, long)]
    pub(super) service: Option<String>,
    #[command(flatten)]
    pub(super) selector: BytecodeInstanceSelectorArgs,
    #[arg(
        short = 'j',
        long,
        alias = "value",
        alias = "json",
        help = "JSON value, or - to read it from stdin"
    )]
    pub(super) value_json: Option<String>,
    #[arg(
        help = "Source text",
        long = "str",
        visible_alias = "source",
        alias = "value-str",
        allow_hyphen_values = true
    )]
    pub(super) value_str: Option<String>,
    #[arg(
        help = "Read the source from a file instead of an argument; use this for large scripts that exceed the OS command-line length limit",
        long,
        alias = "src-file",
        value_name = "PATH"
    )]
    pub(super) source_file: Option<PathBuf>,
    #[arg(help = "Allow edits inside linked packages", long)]
    pub(super) override_packages: bool,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

#[derive(Parser)]
pub(super) struct BytecodeExplorerBatchArgs {
    #[command(flatten)]
    pub(super) input: BytecodeFileArgs,
    #[arg(help = "Path that operations without a target of their own read (default: the service)")]
    pub(super) target: Option<String>,
    #[arg(help = "Service that owns the store", short, long, default_value = "")]
    pub(super) service: String,
    #[arg(help = "Project root directory", long)]
    pub(super) project_root: Option<PathBuf>,
    #[arg(
        help = "The operations: JSON, a file of it, or - for stdin",
        short = 'j',
        short_alias = 'J',
        long,
        aliases = ["ops-json", "ops-file", "batch"],
        value_name = "JSON|PATH"
    )]
    pub(super) ops: PathBuf,
    #[arg(
        help = "Detail level: compact, summary, detail or full",
        short,
        long,
        alias = "mode"
    )]
    pub(super) output: Option<String>,
    #[arg(
        help = "Fields or preset for search results (comma-separated or repeated)",
        short = 'F',
        long,
        alias = "fs",
        value_delimiter = ','
    )]
    pub(super) fields: Vec<String>,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BytecodeExplorerBatchRequest {
    pub(super) ops: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum BytecodeBatchFields {
    Csv(String),
    List(Vec<String>),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct BytecodeExplorerBatchOp {
    #[serde(rename = "type", alias = "op", alias = "kind")]
    pub(super) op: String,
    #[serde(alias = "rid", alias = "request_id")]
    pub(super) request_id: Option<String>,
    #[serde(alias = "o")]
    pub(super) output: Option<String>,
    pub(super) fields: Option<BytecodeBatchFields>,
    #[serde(alias = "q")]
    pub(super) query: Option<String>,
    #[serde(alias = "l")]
    pub(super) limit: Option<usize>,
    #[serde(alias = "id", alias = "settings_id")]
    pub(super) settings_id: Option<String>,
    #[serde(alias = "x")]
    pub(super) index: Option<usize>,
    #[serde(alias = "n")]
    pub(super) name: Option<String>,
    #[serde(alias = "class", alias = "c", alias = "class_name")]
    pub(super) class_name: Option<String>,
    #[serde(
        alias = "parentId",
        alias = "pid",
        alias = "parent_settings_id",
        alias = "parent_id"
    )]
    pub(super) parent_settings_id: Option<String>,
    #[serde(
        default,
        alias = "pathSegments",
        alias = "path_segments",
        deserialize_with = "deserialize_batch_path"
    )]
    pub(super) path: Option<String>,
    #[serde(default, alias = "ords", alias = "path_ordinals")]
    pub(super) path_ordinals: Vec<usize>,
    #[serde(default, alias = "props")]
    pub(super) properties: Vec<String>,
    #[serde(default, alias = "attrs")]
    pub(super) attributes: Vec<String>,
    pub(super) tag: Option<String>,
}

fn deserialize_batch_path<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    match Option::<serde_json::Value>::deserialize(deserializer)? {
        None => Ok(None),
        Some(serde_json::Value::String(path)) => Ok(Some(path)),
        Some(serde_json::Value::Array(names)) if names.iter().all(serde_json::Value::is_string) => {
            Ok(Some(serde_json::Value::Array(names).to_string()))
        }
        Some(_) => Err(serde::de::Error::custom(
            "path must be a string or an array of string segments",
        )),
    }
}

#[derive(Parser)]
pub(super) struct BytecodeAddInstanceArgs {
    #[command(flatten)]
    pub(super) input: BytecodeFileArgs,
    #[arg(skip)]
    pub(super) service_hint: Option<String>,
    #[arg(
        help = "Name of the new instance",
        short,
        long,
        required_unless_present = "batch"
    )]
    pub(super) name: Option<String>,
    #[arg(
        help = "Class name of the new instance",
        short,
        long,
        alias = "class",
        required_unless_present = "batch"
    )]
    pub(super) class_name: Option<String>,
    #[arg(help = "Settings ID to assign", short = 'i', long, alias = "id")]
    pub(super) settings_id: Option<String>,
    #[arg(
        help = "Apply many edits at once, given as JSON ops (add, upsert, set, clone, rename, move, remove): a file, - for stdin, or inline JSON",
        short = 'J',
        long,
        value_name = "PATH",
        num_args = 0..=1,
        default_missing_value = "-",
        conflicts_with_all = [
            "settings_file",
            "name",
            "class_name",
            "settings_id",
            "parent_index",
            "parent_settings_id",
            "parent_name",
            "parent_class_name",
            "no_parent",
            "properties",
            "attributes",
        ]
    )]
    pub(super) batch: Option<PathBuf>,
    #[command(flatten)]
    pub(super) parent: BytecodeParentArgs,
    #[arg(
        help = "Property, or attribute as @NAME=VALUE (repeatable)",
        short,
        long = "property",
        value_name = "NAME=VALUE"
    )]
    pub(super) properties: Vec<String>,
    #[arg(
        help = "Push the new instance (with --batch, every touched instance, one push per store) to the open Studio place right away, no review",
        long
    )]
    pub(super) push: bool,
    #[arg(
        help = "Attribute (repeatable)",
        short,
        long = "attribute",
        value_name = "NAME=VALUE"
    )]
    pub(super) attributes: Vec<String>,
    #[arg(help = "Allow edits inside linked packages", long)]
    pub(super) override_packages: bool,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

#[derive(Args, Default)]
pub(super) struct BytecodeParentArgs {
    #[arg(help = "Parent path in the service (default: the service)")]
    pub(super) parent: Option<String>,
    #[arg(help = "Parent store index", short = 'x', long)]
    pub(super) parent_index: Option<usize>,
    #[arg(
        help = "Parent settings ID or path",
        short = 'I',
        long = "parent",
        aliases = ["parent-settings-id", "parent-id"],
        value_name = "ID|PATH"
    )]
    pub(super) parent_settings_id: Option<String>,
    #[arg(help = "Parent exact name", short = 'N', long)]
    pub(super) parent_name: Option<String>,
    #[arg(help = "Parent class name", short = 'C', long, alias = "parent-class")]
    pub(super) parent_class_name: Option<String>,
    #[arg(help = "Place at the service root", long, alias = "root")]
    pub(super) no_parent: bool,
}

impl BytecodeParentArgs {
    /// The parent as an ID or a path, where it was given as one.
    pub(crate) fn typed(&self) -> Option<&str> {
        self.parent
            .as_deref()
            .or(self.parent_settings_id.as_deref())
    }
}

#[derive(Parser)]
pub(super) struct BytecodeRemoveInstanceArgs {
    #[command(flatten)]
    pub(super) input: BytecodeFileArgs,
    #[command(flatten)]
    pub(super) selector: BytecodeInstanceSelectorArgs,
    #[arg(
        help = "More targets to remove in the same call (names or dotted paths)",
        value_name = "TARGET"
    )]
    pub(super) more_targets: Vec<String>,
    #[arg(
        help = "Remove every instance under the target (the whole service without one) that matches this query, written as for `rbx f --where` (Text=Buy is the whole text, Text=*Buy* a part of it)",
        long = "where",
        value_name = "QUERY"
    )]
    pub(super) where_query: Option<String>,
    #[arg(
        help = "Also destroy the removed instances in the open place at once (no review); the result's `studio` counts them",
        long
    )]
    pub(super) push: bool,
    #[arg(help = "Keep descendants", short = 'R', long)]
    pub(super) no_recursive: bool,
    #[arg(help = "Allow edits inside linked packages", long)]
    pub(super) override_packages: bool,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

#[derive(Parser)]
pub(super) struct BytecodeDesyncPackageLinkArgs {
    #[command(flatten)]
    pub(super) input: BytecodeFileArgs,
    #[arg(help = "Service that owns the target", short, long, default_value = "")]
    pub(super) service: String,
    #[command(flatten)]
    pub(super) selector: BytecodeInstanceSelectorArgs,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

#[derive(Parser)]
pub(super) struct BytecodeExportModelArgs {
    #[command(flatten)]
    pub(super) input: BytecodeFileArgs,
    #[arg(help = "Service that owns the source", short, long, default_value = "")]
    pub(super) service: String,
    #[command(flatten)]
    pub(super) selector: BytecodeInstanceSelectorArgs,
    #[arg(help = "Model file to write", short, long, value_name = "PATH")]
    pub(super) output: PathBuf,
    #[arg(help = "Output format", long, value_name = "rbxm|rbxmx")]
    pub(super) format: Option<String>,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

#[derive(Parser)]
pub(super) struct BytecodeExportPlaceArgs {
    #[command(flatten)]
    pub(super) project: ProjectSourceArgs,
    #[arg(
        help = "Services to build from the project (comma-separated or repeated); the base keeps its others",
        short,
        long,
        value_delimiter = ','
    )]
    pub(super) services: Vec<String>,
    #[arg(help = "Place file to write", short, long, value_name = "PATH")]
    pub(super) output: PathBuf,
    #[arg(help = "Output format", long, value_name = "rbxl|rbxlx")]
    pub(super) format: Option<String>,
    #[arg(
        help = "Place file whose unsynced services and root fields are kept (default: the one `rbx pi` imported)",
        long,
        value_name = "PATH"
    )]
    pub(super) base: Option<PathBuf>,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

#[derive(Parser)]
pub(super) struct BytecodeImportModelArgs {
    #[command(flatten)]
    pub(super) input: BytecodeFileArgs,
    #[arg(help = "Service that owns the parent", short, long, default_value = "")]
    pub(super) service: String,
    #[arg(help = "Model file to import", short, long, value_name = "PATH")]
    pub(super) model: PathBuf,
    #[command(flatten)]
    pub(super) parent: BytecodeParentArgs,
    #[arg(
        help = "Push the imported instances to the open Studio place right away, no review",
        long
    )]
    pub(super) push: bool,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

#[derive(Parser)]
pub(super) struct SyncWallyPackagesArgs {
    #[command(flatten)]
    pub(super) project: ProjectSourceArgs,
    #[arg(
        help = "wally.toml path",
        long,
        value_name = "PATH",
        default_value = "wally.toml"
    )]
    pub(super) manifest: PathBuf,
    #[arg(
        help = "Wally executable",
        long,
        value_name = "COMMAND",
        default_value = "wally"
    )]
    pub(super) wally_path: String,
    #[arg(
        help = "Packages directory",
        long,
        value_name = "PATH",
        default_value = "Packages"
    )]
    pub(super) packages_dir: PathBuf,
    #[arg(
        help = "Service for shared packages [default: the one of the last sync, else ReplicatedStorage]",
        long
    )]
    pub(super) target_service: Option<String>,
    #[arg(
        help = "Instance name for shared packages [default: the one of the last sync, else Packages]",
        long
    )]
    pub(super) target_name: Option<String>,
    #[arg(
        help = "Realms to import (comma-separated or repeated): shared, server, dev. Server/dev are imported only when their package directory exists",
        long,
        value_name = "LIST",
        value_delimiter = ',',
        default_value = "shared,server,dev"
    )]
    pub(super) realms: Vec<String>,
    #[arg(
        help = "ServerPackages directory",
        long,
        value_name = "PATH",
        default_value = "ServerPackages"
    )]
    pub(super) server_packages_dir: PathBuf,
    #[arg(
        help = "Service for server packages [default: the one of the last sync, else ServerStorage]",
        long
    )]
    pub(super) server_target_service: Option<String>,
    #[arg(
        help = "Instance name for server packages [default: the one of the last sync, else ServerPackages]",
        long
    )]
    pub(super) server_target_name: Option<String>,
    #[arg(
        help = "DevPackages directory",
        long,
        value_name = "PATH",
        default_value = "DevPackages"
    )]
    pub(super) dev_packages_dir: PathBuf,
    #[arg(
        help = "Service for dev packages [default: the one of the last sync, else ReplicatedStorage]",
        long
    )]
    pub(super) dev_target_service: Option<String>,
    #[arg(
        help = "Instance name for dev packages [default: the one of the last sync, else DevPackages]",
        long
    )]
    pub(super) dev_target_name: Option<String>,
    #[arg(
        help = "Re-import even when wally.lock is unchanged since the last sync",
        long
    )]
    pub(super) force: bool,
    #[arg(help = "Import the packages that are there without installing", long)]
    pub(super) skip_install: bool,
    #[arg(
        help = "Take the newest versions that wally.toml allows, of all packages or of those named",
        long,
        value_name = "PACKAGE",
        num_args = 0..,
        conflicts_with = "skip_install"
    )]
    pub(super) update: Option<Vec<String>>,
    #[arg(help = "Include full paths and IDs", long)]
    pub(super) details: bool,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

#[derive(Parser)]
pub(super) struct LinkApplyArgs {
    #[command(flatten)]
    pub(super) project: ProjectSourceArgs,
    #[arg(
        help = "Link manifest path",
        long,
        value_name = "PATH",
        default_value = "renium-link.json"
    )]
    pub(super) manifest: PathBuf,
    #[arg(
        help = "Apply only the link with this id (default: all links)",
        long,
        value_name = "ID"
    )]
    pub(super) link: Option<String>,
    #[arg(
        help = "Report drift only; do not write files, settings, or the lockfile",
        long
    )]
    pub(super) check: bool,
    #[arg(
        help = "Include unchanged package targets in changedPaths/targetSettingsIds so explicit Studio pushes can upsert the already-materialized subtree",
        long
    )]
    pub(super) force_targets: bool,
    #[arg(
        help = "Force-apply one specific target as {\"service\":\"...\",\"path\":[...],\"ords\":[...]}. Repeatable.",
        long,
        value_name = "JSON"
    )]
    pub(super) force_target: Vec<String>,
    #[arg(
        help = "Never fetch git/wally sources; fail if a remote source is not cached",
        long
    )]
    pub(super) offline: bool,
    #[arg(
        help = "Exit with an error (ok:false) when any link resolves with a warning. Recommended for CI so unreachable or invalid sources fail the build",
        long
    )]
    pub(super) strict: bool,
    #[arg(
        help = "Git executable",
        long,
        value_name = "COMMAND",
        default_value = "git"
    )]
    pub(super) git_path: String,
    #[arg(
        help = "Wally executable",
        long,
        value_name = "COMMAND",
        default_value = "wally"
    )]
    pub(super) wally_path: String,
    #[arg(
        help = "Where cloned git/wally sources are cached. Overrides the manifest cacheDir",
        long,
        value_name = "PATH"
    )]
    pub(super) cache_dir: Option<PathBuf>,
    #[arg(
        help = "Only re-pack and apply the experience's shared links; runs from anywhere inside the experience",
        long
    )]
    pub(super) experience: bool,
    #[arg(
        help = "Apply experience-shared packages as their source dictates: move files the package does not own to .renium/link-replaced and write read-only script files",
        long,
        hide = true
    )]
    pub(super) shared_consumer: bool,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

#[derive(Parser)]
pub(super) struct LinkBreakArgs {
    #[command(flatten)]
    pub(super) project: ProjectSourceArgs,
    #[arg(
        help = "Link manifest path",
        long,
        value_name = "PATH",
        default_value = "renium-link.json"
    )]
    pub(super) manifest: PathBuf,
    #[arg(help = "Break every target of this link id", long, value_name = "ID")]
    pub(super) link: Option<String>,
    #[arg(
        help = "Break a single target: its service, for a --path that does not start with it",
        long
    )]
    pub(super) service: Option<String>,
    #[arg(
        help = "Break a single target: its path, Service.Folder.Name or a JSON array",
        long = "path",
        value_name = "PATH"
    )]
    pub(super) path_segments_json: Option<String>,
    #[arg(
        help = "Sibling ordinals for --path as a JSON array",
        long = "ords",
        alias = "path-ordinals",
        value_name = "JSON",
        default_value = "[]"
    )]
    pub(super) path_ordinals_json: String,
    #[arg(
        help = "Remove the selected target from the link manifest instead of retaining it as temporarily broken",
        long
    )]
    pub(super) remove: bool,
    #[arg(
        help = "Where cloned git/wally sources are cached. Overrides the manifest cacheDir",
        long,
        value_name = "PATH"
    )]
    pub(super) cache_dir: Option<PathBuf>,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

#[derive(Parser)]
pub(super) struct LinkStatusArgs {
    #[command(flatten)]
    pub(super) project: ProjectSourceArgs,
    #[arg(
        help = "Link manifest path",
        long,
        value_name = "PATH",
        default_value = "renium-link.json"
    )]
    pub(super) manifest: PathBuf,
    #[arg(
        help = "Where cloned git/wally sources are cached. Overrides the manifest cacheDir",
        long,
        value_name = "PATH"
    )]
    pub(super) cache_dir: Option<PathBuf>,
    #[arg(
        help = "Only report the experience's shared links; runs from anywhere inside the experience",
        long
    )]
    pub(super) experience: bool,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

#[derive(Parser)]
pub(super) struct LinkAddArgs {
    #[command(flatten)]
    pub(super) project: ProjectSourceArgs,
    #[arg(
        help = "Link manifest path",
        long,
        value_name = "PATH",
        default_value = "renium-link.json"
    )]
    pub(super) manifest: PathBuf,
    #[arg(
        help = "Stable link id; defaults to a slug of the first target name",
        long
    )]
    pub(super) id: Option<String>,
    #[arg(
        help = "Source kind: local | git | wally",
        long,
        value_name = "KIND",
        default_value = "local"
    )]
    pub(super) source_type: String,
    #[arg(
        help = "local: file/dir path. git: repo url. wally: package name (scope/name). Optional when --id refers to an existing link (inserting it elsewhere)",
        long,
        value_name = "VALUE"
    )]
    pub(super) source: Option<String>,
    #[arg(
        help = "git ref (branch/tag/commit) or wally version requirement",
        long = "ref",
        value_name = "REF"
    )]
    pub(super) source_ref: Option<String>,
    #[arg(
        help = "git subpath within the repo",
        long = "subpath",
        value_name = "PATH"
    )]
    pub(super) source_subpath: Option<String>,
    #[command(flatten)]
    pub(super) target: LinkTargetArgs,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

#[derive(Args)]
pub(super) struct LinkTargetArgs {
    #[arg(
        help = "Target service, for a --path that does not start with it",
        long
    )]
    pub(super) service: Option<String>,
    #[arg(
        help = "Target path: Service.Folder.Name (Name[2] for the second of that name), or a JSON array where a name holds a dot",
        long = "path",
        value_name = "PATH"
    )]
    pub(super) path_segments_json: String,
    #[arg(
        help = "Sibling ordinals for --path as a JSON array",
        long = "ords",
        alias = "path-ordinals",
        value_name = "JSON",
        default_value = "[]"
    )]
    pub(super) path_ordinals_json: String,
    #[arg(
        help = "Mark the link writable (targets are editable, not reverted)",
        long
    )]
    pub(super) writable: bool,
}

#[derive(Parser)]
pub(super) struct LinkMoveTargetArgs {
    #[command(flatten)]
    pub(super) project: ProjectSourceArgs,
    #[arg(
        help = "Link manifest path",
        long,
        value_name = "PATH",
        default_value = "renium-link.json"
    )]
    pub(super) manifest: PathBuf,
    #[arg(
        help = "Current service, for an --old-path that does not start with it",
        long,
        value_name = "SERVICE"
    )]
    pub(super) old_service: Option<String>,
    #[arg(
        help = "Current target path: Service.Folder.Name or a JSON array",
        long = "old-path",
        value_name = "PATH"
    )]
    pub(super) old_path_segments_json: String,
    #[arg(
        help = "Current sibling ordinals (JSON array)",
        long = "old-ords",
        value_name = "JSON",
        default_value = "[]"
    )]
    pub(super) old_path_ordinals_json: String,
    #[arg(
        help = "New service, for a --new-path that does not start with it",
        long,
        value_name = "SERVICE"
    )]
    pub(super) new_service: Option<String>,
    #[arg(
        help = "New target path: Service.Folder.Name or a JSON array",
        long = "new-path",
        value_name = "PATH"
    )]
    pub(super) new_path_segments_json: String,
    #[arg(
        help = "New sibling ordinals (JSON array)",
        long = "new-ords",
        value_name = "JSON",
        default_value = "[]"
    )]
    pub(super) new_path_ordinals_json: String,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

#[derive(Parser)]
#[command(
    about = "Pack an existing instance subtree into a reusable bytecode package and register it as a link target"
)]
pub(super) struct LinkPackArgs {
    #[command(flatten)]
    pub(super) project: ProjectSourceArgs,
    #[arg(
        help = "Link manifest path",
        long,
        value_name = "PATH",
        default_value = "renium-link.json"
    )]
    pub(super) manifest: PathBuf,
    #[arg(
        help = "Project folder where bytecode packages are stored (commit it to share packages with the repo). Omit to save into the per-user global library (Documents/Renium/Packages), usable from any project on this machine",
        long,
        value_name = "PATH"
    )]
    pub(super) link_folder: Option<PathBuf>,
    #[arg(
        help = "Package / link id; defaults to a slug of the instance name",
        long
    )]
    pub(super) id: Option<String>,
    #[command(flatten)]
    pub(super) target: LinkTargetArgs,
    #[arg(
        help = "Share the subtree from this place with the experience's other places: the package goes to <experience>/links, every place that has the same path follows it read-only, and this place stays editable",
        long,
        conflicts_with = "link_folder"
    )]
    pub(super) share: bool,
    #[arg(
        help = "With --share, also create the subtree in places that lack it",
        long,
        requires = "share"
    )]
    pub(super) all_places: bool,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

#[derive(Parser)]
#[command(about = "Delete a bytecode package link and optionally resolve/delete existing uses")]
pub(super) struct LinkDeletePackageArgs {
    #[command(flatten)]
    pub(super) project: ProjectSourceArgs,
    #[arg(
        help = "Link manifest path",
        long,
        value_name = "PATH",
        default_value = "renium-link.json"
    )]
    pub(super) manifest: PathBuf,
    #[arg(help = "Package / link id to delete", long)]
    pub(super) id: String,
    #[arg(
        help = "delete-unused | delete-uses | unlink-uses",
        long,
        default_value = "delete-unused"
    )]
    pub(super) action: String,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}

#[derive(Parser)]
pub(super) struct BytecodeRepackArgs {
    #[command(flatten)]
    pub(super) project: ProjectSourceArgs,
    #[arg(help = "Stores or services to upgrade", value_name = "SERVICE_OR_FILE")]
    pub(super) paths: Vec<PathBuf>,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(super) pretty: bool,
}
