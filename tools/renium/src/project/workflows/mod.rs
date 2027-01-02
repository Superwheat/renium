use std::cell::LazyCell;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use walkdir::WalkDir;

use crate::automation::StudioReopenTarget;
use crate::automation::presence::WaitNote;
use crate::automation::tools::{relative, source_tree};
use crate::bytecode::add_batch::{apply_store_batch, parse_batch_ops};
use crate::bytecode::target::{follows_in_run, run_name};
use crate::cli::rojo::{self, RojoKind};
use crate::cli::{ProjectSourceArgs, SyncWallyPackagesArgs};
use crate::editor::sync::is_lua_source_class;
use crate::project::config::{self, LoadedProject, PROJECT_FILE_NAME};
use crate::project::experience::{
    EXPERIENCE_FILE, find_experience_root, load_experience, no_place_chosen,
};
use crate::project::git_filter;
use crate::project::package_links::{WallyMissing, behind_shared_note, sync_wally_packages_result};
use crate::project::storage::service_directories;
use crate::rbx::model::{ProjectPlace, RbxPlaceFormat};
use crate::settings::bytecode::outline::{Outline, OutlinedFile};
use crate::studio::automation::PollWait;
use crate::studio::headless;
use crate::studio::renium::{self, Kind};
use crate::system::LockRecover;
use crate::system::files::{
    absolutize_for_daemon as absolute_path, atomic_write_file, exact_path_key as path_text,
    path_extension_is, path_word, place_file_path, unless_gone, write_bytes_if_changed,
};
use crate::system::tools::{child_command, plain_text, tail_text};

mod build_watch;
mod place_facts;
mod recovery;
#[cfg(target_os = "linux")]
pub(crate) mod sign_in_turn;
pub(crate) use place_facts::{keep_place_facts, last_place_name};
pub(crate) use recovery::set_aside_recovery_files;
#[cfg(target_os = "linux")]
pub(crate) mod vinegar;
#[cfg(windows)]
pub(crate) mod windows_launch;

use build_watch::{package_uses_roblox_ts, roblox_ts_command, should_run_tool, watch_build};
use place_facts::Marks;

const CLI_DOCS: &str = include_str!("../../../README.md");
const AGENT_POINTER: &str =
    include_str!("../../../../renium-vscode-extension/resources/RENIUM.pointer.md");
/// Claude Code reads CLAUDE.md itself and inlines `@RENIUM.md`, so the guide
/// is in context before the first command instead of costing a read.
const CLAUDE_POINTER: &str =
    include_str!("../../../../renium-vscode-extension/resources/CLAUDE.pointer.md");
const PROJECT_INSTRUCTIONS_FILE: &str = "RENIUM.md";
const PROJECT_GUIDES_DIRECTORY: &str = "RENIUM";
const AGENT_VERSION_PREFIX: &str = "<!-- renium-version: ";
const AGENT_VERSION_SUFFIX: &str = " -->";

#[derive(Args)]
pub struct InitArgs {
    #[arg(help = "Project folder (created when missing)", default_value = ".")]
    pub path: PathBuf,
    #[arg(
        help = "Also set up these features, comma-separated",
        long,
        value_delimiter = ',',
        value_name = "FEATURE"
    )]
    pub with: Vec<InitFeature>,
    #[arg(
        help = "The Rojo project file to go by, where the folder holds several",
        long,
        value_name = "FILE"
    )]
    pub rojo: Option<PathBuf>,
    #[arg(
        help = "Write the guides for AI agents (AGENTS.md, CLAUDE.md, RENIUM.md and RENIUM/): auto does where an agent runs or is installed",
        long,
        value_enum,
        default_value_t = Guides::Auto
    )]
    pub guides: Guides,
    #[arg(
        help = "Begin a new Rojo project of this kind, which Rojo and Renium both read",
        long,
        value_enum,
        conflicts_with_all = ["rojo", "preview"]
    )]
    pub kind: Option<RojoKind>,
    #[arg(help = "With --kind, make no Git repository", long)]
    pub skip_git: bool,
    #[arg(help = "Print the plan without writing files", long)]
    pub preview: bool,
}

fn lies_in_a_repository(root: &Path) -> bool {
    root.ancestors().any(|folder| folder.join(".git").exists())
}

fn git_is_here() -> bool {
    let version = ["--version".to_string()];
    crate::system::tools::run_git_checked("git", &version, &std::env::temp_dir()).is_ok()
}

/// When a project gets the guides for AI agents.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum Guides {
    #[default]
    Auto,
    Always,
    Never,
}

impl Guides {
    /// What the settings of the project at `root` say.
    fn of(root: &Path) -> Self {
        let config = config::load_merged_config(root).ok();
        let setting = config
            .as_ref()
            .and_then(|config| config["agentGuides"].as_str());
        setting
            .and_then(|setting| Self::from_str(setting, true).ok())
            .unwrap_or_default()
    }

    /// Whether a project without the guides gets them, by whether an agent
    /// is there to read them.
    fn adds(self, for_an_agent: bool) -> bool {
        match self {
            Self::Auto => for_an_agent,
            Self::Always => true,
            Self::Never => false,
        }
    }
}

/// Whether an AI agent runs this command.
pub(crate) fn an_agent_runs_this() -> bool {
    const VARS: [&str; 11] = [
        "RENIUM_VIA_MCP",
        "CLAUDECODE",
        "CLAUDE_CODE_ENTRYPOINT",
        "CODEX_THREAD_ID",
        "T3_ACP_MCP_NODE",
        "T3_ACP_MCP_CALL",
        "ANTIGRAVITY_AGENT",
        "CURSOR_AGENT",
        "OPENCODE",
        "WINDSURF_AGENT",
        "GEMINI_CLI",
    ];
    cfg!(test)
        || VARS
            .iter()
            .any(|name| env::var_os(name).is_some_and(|value| !value.is_empty()))
}

/// Writes the guides into the new project at `root`, where an agent may read
/// them.
pub(crate) fn guide_new_project(root: &Path) -> Result<()> {
    let has = root.join(PROJECT_INSTRUCTIONS_FILE).is_file();
    if has || Guides::of(root).adds(an_agent_is_here()) {
        refresh_agent_instructions(root)?;
    }
    Ok(())
}

/// Whether an AI agent runs this command or is installed for this user.
fn an_agent_is_here() -> bool {
    an_agent_runs_this() || !crate::app::agent_hints::targets().is_empty()
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum, PartialOrd, Ord)]
pub enum InitFeature {
    #[value(
        help = "The floor, spawn, light and settings of a new place in Studio, for a game made from nothing"
    )]
    Baseplate,
    Git,
    Wally,
    Selene,
    Docs,
    RobloxTs,
}

#[derive(Clone, Args)]
pub struct BuildArgs {
    #[arg(
        help = "Project file to build, or the folder it is in (default: this folder)",
        value_name = "PROJECT"
    )]
    pub source: Option<PathBuf>,
    #[arg(
        help = "File to write: .rbxl or .rbxlx for the place, .rbxm or .rbxmx for one instance (default: build/NAME)",
        short,
        long,
        value_name = "PATH"
    )]
    pub output: Option<PathBuf>,
    #[arg(help = "Project file to build instead of the nearest one", long)]
    pub project: Option<PathBuf>,
    #[arg(help = "Build again after every change of the files", long)]
    pub watch: bool,
    #[arg(help = "Also write sourcemap.json", long)]
    pub sourcemap: bool,
    #[arg(
        help = "Build a Studio plugin, a model file; NAME.rbxm puts it into Studio's Plugins folder",
        short,
        long,
        value_name = "NAME.rbxm",
        num_args = 0..=1
    )]
    pub plugin: Option<Option<PathBuf>>,
    #[arg(
        help = "The instance a model file is built of (default: buildTarget of the project)",
        long,
        value_name = "SERVICE.INSTANCE"
    )]
    pub target: Option<String>,
    #[arg(help = "Install the packages of wally.toml first", long, value_enum, default_value_t = ToolPolicy::Auto)]
    pub wally: ToolPolicy,
    #[arg(help = "Run the roblox-ts compiler first", long = "ts", value_enum, default_value_t = ToolPolicy::Auto)]
    pub typescript: ToolPolicy,
}

impl BuildArgs {
    /// A build of `loaded` into `output`.
    pub(crate) fn of(loaded: &LoadedProject, output: &Path) -> Self {
        let mut args = Self {
            source: None,
            output: Some(output.to_path_buf()),
            project: Some(loaded.path.clone()),
            watch: false,
            sourcemap: false,
            plugin: None,
            target: None,
            wally: ToolPolicy::Auto,
            typescript: ToolPolicy::Auto,
        };
        args.leave_tools_to_the_team(loaded);
        args
    }

    /// A project that Rojo builds too has steps of its own for its packages and
    /// its compiler, whose work an install or another compile would undo.
    fn leave_tools_to_the_team(&mut self, loaded: &LoadedProject) {
        if !loaded.shares_with_rojo() {
            return;
        }
        for tool in [&mut self.wally, &mut self.typescript] {
            if *tool == ToolPolicy::Auto {
                *tool = ToolPolicy::Never;
            }
        }
    }

    /// Takes the words that stand for the project out of the arguments: Rojo's
    /// `build PROJECT`, not `build Game.rbxl` nor `--plugin NAME.rbxm`.
    pub(crate) fn take_source(&mut self) -> Option<PathBuf> {
        let is_built = |path: &PathBuf| {
            path_extension_is(path, &["rbxl", "rbxlx", "rbxm", "rbxmx"]) && !path.is_dir()
        };
        if self.output.is_none() {
            self.output = self.source.take_if(|path| is_built(path));
        }
        let after_plugin = self
            .plugin
            .as_mut()
            .and_then(|name| name.take_if(|name| !is_built(name)));
        self.source.take().or(after_plugin)
    }
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
pub enum ToolPolicy {
    Auto,
    Always,
    Never,
}

#[derive(Args)]
pub struct DoctorArgs {
    #[arg(help = "Folder to check", long, default_value = ".")]
    pub root: PathBuf,
    #[arg(help = "Project file to check instead of the nearest one", long)]
    pub project: Option<PathBuf>,
    #[arg(help = "Print the checks as JSON", long)]
    pub json: bool,
    #[arg(
        help = "Write a diagnostics bundle to this path (a .zip path gets an archive, any other path a folder)",
        long,
        value_name = "PATH"
    )]
    pub bundle: Option<PathBuf>,
}

#[derive(Args)]
pub struct DocsArgs {
    #[arg(
        help = "Renium guide (sync, playtest, runtime, data, ...) or README heading; a Roblox class, member, enum or datatype (Humanoid.MoveTo), or several; words for a job (undo a change, take a screenshot), or words to find in Roblox's creator guides (data stores retry; `roblox WORDS` for those alone); without one the guides are listed, `readme` prints the README"
    )]
    pub topic: Vec<String>,
    #[arg(
        help = "Serve the text on a local HTTP port instead of printing it",
        long
    )]
    pub serve: bool,
    #[arg(
        help = "Port for --serve (0 picks a free one)",
        long,
        default_value_t = 0
    )]
    pub port: u16,
}

#[derive(Args)]
pub struct DaemonArgs {
    #[command(subcommand)]
    pub command: DaemonCommand,
}

#[derive(Subcommand)]
pub enum DaemonCommand {
    /// List the daemons of this computer.
    List,
    /// Show one daemon and what it is doing.
    Status(DaemonTargetArgs),
    /// End a daemon; the next command that needs one starts it again.
    Stop(DaemonTargetArgs),
    /// Remove the notes of daemons that no longer run.
    Clean,
}

#[derive(Args)]
pub struct DaemonTargetArgs {
    #[arg(help = "Daemon name (default: the --daemon NAME in effect, else default)")]
    pub name: Option<String>,
    #[arg(help = "Every daemon", long)]
    pub all: bool,
    #[arg(help = "With stop: end it without asking what it is doing", long)]
    pub force: bool,
}

impl DaemonTargetArgs {
    fn name(&self) -> String {
        daemon_target_name(
            self.name.as_deref(),
            std::env::var("RENIUM_DAEMON_NAME").ok().as_deref(),
        )
    }
}

/// The daemon a `dm` command addresses: the positional name, else the
/// `--daemon NAME` (or `RENIUM_DAEMON_NAME`) in effect, else the default.
fn daemon_target_name(explicit: Option<&str>, selected: Option<&str>) -> String {
    explicit
        .or(selected)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("default")
        .to_string()
}

#[derive(Args)]
pub struct StudioArgs {
    #[arg(
        value_name = "TARGET",
        help = "Place file, PLACE_ID or UNIVERSE_ID:PLACE_ID to open; the project's place when omitted"
    )]
    pub file: Option<PathBuf>,
    #[arg(help = "Project file that owns the place", long)]
    pub project: Option<PathBuf>,
    #[arg(
        help = "Report the Studio executable and the resolved file without launching",
        long
    )]
    pub check: bool,
    #[arg(
        help = "Return right after the launch instead of waiting for the place to connect",
        long
    )]
    pub no_wait: bool,
}

#[derive(Serialize)]
struct InitPlan {
    root: PathBuf,
    create: Vec<String>,
    update: Vec<String>,
    keep: Vec<String>,
    directories: Vec<String>,
    /// The Rojo project file the project goes by.
    #[serde(rename = "rojoProject", skip_serializing_if = "Option::is_none")]
    rojo_project: Option<String>,
    #[serde(rename = "leftOut", skip_serializing_if = "Vec::is_empty")]
    left_out: Vec<String>,
    /// The sources a new project file maps, each with its place in the game.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    mapped: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
}

#[derive(Serialize)]
struct DoctorCheck {
    name: String,
    status: &'static str,
    detail: String,
    action: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DaemonDiscovery {
    name: String,
    host: String,
    control_port: u16,
    #[serde(default)]
    bridge_ports: Vec<u16>,
    pid: u32,
    #[serde(default)]
    process_start_identity: Option<String>,
}

impl DaemonDiscovery {
    /// Whether the daemon that wrote this record still runs. Its PID alone
    /// does not say so: once the daemon exits, the system hands the number to
    /// any later process.
    fn is_running(&self) -> bool {
        self.process_start_identity
            .as_deref()
            .is_some_and(|identity| crate::daemon::is_recorded_process(self.pid, identity))
    }
}

/// Whether init has Git show the stores, which goes into its plan.
fn plans_attributes(
    args: &InitArgs,
    root: &Path,
    create: &mut Vec<String>,
    update: &mut Vec<String>,
) -> bool {
    let shows = !args.with.contains(&InitFeature::Git) && git_filter::to_be_shown(root);
    if shows {
        let changed = root.join(".gitattributes").exists();
        let files = if changed { update } else { create };
        files.push(".gitattributes".to_string());
    }
    shows
}

fn leave_guides_out(files: &mut Vec<(PathBuf, Vec<u8>)>, root: &Path) {
    let guides = [
        PROJECT_INSTRUCTIONS_FILE,
        PROJECT_GUIDES_DIRECTORY,
        "AGENTS.md",
        "CLAUDE.md",
    ];
    let guides = guides.map(|name| root.join(name));
    files.retain(|(path, _)| !guides.iter().any(|guide| path.starts_with(guide)));
}

pub fn run_init(mut args: InitArgs) -> Result<()> {
    let root = absolute_path(&args.path);
    let is_new = args.kind.is_none() && args.rojo.is_none() && !args.preview;
    if is_new && rojo::called_as_rojo() && !rojo::holds_a_project(&root)? {
        args.kind = Some(RojoKind::Place);
    }
    if let Some(kind) = args.kind {
        rojo::start_project(&root, kind)?;
        let wants_git = !args.skip_git && !args.with.contains(&InitFeature::Git);
        if wants_git && !lies_in_a_repository(&root) && git_is_here() {
            args.with.push(InitFeature::Git);
        }
    }
    let rojo_project = rojo_project_to_go_by(&root, args.rojo.as_deref())?;
    let written_project = new_roblox_ts_project(&args, &root, rojo_project.as_deref())?;
    let starts_roblox_ts = written_project.is_some();
    let guided =
        root.join(PROJECT_INSTRUCTIONS_FILE).is_file() || args.guides.adds(an_agent_is_here());
    let source_root = match &rojo_project {
        Some(path) => config::convert_rojo_project(path)?.source_root,
        None if starts_roblox_ts => PathBuf::from("src"),
        None => detect_init_source_root(&root)?,
    };
    let baseplate = args.with.contains(&InitFeature::Baseplate);
    if baseplate {
        crate::automation::reconcile::history::take_back_unfinished(&root)?;
    }
    let holds_instances = fs::read_dir(root.join("instances"));
    if baseplate && holds_instances.is_ok_and(|mut held| held.next().is_some()) {
        bail!(
            "{} has instances of its own already, so it does not start as a new place",
            root.display()
        );
    }
    let mut files = init_files(
        &root,
        &source_root,
        &args,
        rojo_project.as_deref().or(written_project.as_deref()),
    )?;
    if !guided {
        leave_guides_out(&mut files, &root);
    }
    let source_directory = root.join(&source_root);
    validate_init_output_types(&files, &source_directory)?;
    // Where the project has several places, each has a project file of its own.
    let holds_places = root.join(EXPERIENCE_FILE).is_file();
    if holds_places {
        files.retain(|(path, _)| !path.ends_with(PROJECT_FILE_NAME));
    }
    let creates_source =
        rojo_project.is_none() && !starts_roblox_ts && !holds_places && !source_directory.exists();
    let mut create = Vec::new();
    let mut update = Vec::new();
    let mut update_paths = Vec::new();
    let mut keep = Vec::new();
    for (path, bytes) in &files {
        if path.exists() {
            if should_update_instruction_file(path, bytes)? {
                update.push(relative_display(&root, path));
                update_paths.push(path.clone());
            } else {
                keep.push(relative_display(&root, path));
            }
        } else {
            create.push(relative_display(&root, path));
        }
    }
    let shows_in_git = plans_attributes(&args, &root, &mut create, &mut update);
    let mut plan = InitPlan {
        root: root.clone(),
        create,
        update,
        keep,
        directories: creates_source
            .then(|| relative_display(&root, &source_directory))
            .into_iter()
            .collect(),
        rojo_project: rojo_project
            .as_deref()
            .map(|path| relative_display(&root, path)),
        left_out: match &rojo_project {
            Some(path) => config::rojo_left_out(path)?,
            None => Vec::new(),
        },
        mapped: BTreeMap::new(),
        warning: None,
    };
    if args.preview {
        return crate::emit_global_output(
            &serde_json::to_value(&plan)?,
            &format_init_plan("Would initialize", &plan, false),
        );
    }
    let root_existed = root.exists();
    let git_was_absent = args.with.contains(&InitFeature::Git) && !root.join(".git").exists();
    let node_modules_was_absent =
        args.with.contains(&InitFeature::RobloxTs) && !root.join("node_modules").exists();
    let package_locks = if args.with.contains(&InitFeature::RobloxTs) {
        [
            "package-lock.json",
            "pnpm-lock.yaml",
            "yarn.lock",
            "bun.lock",
            "bun.lockb",
        ]
        .into_iter()
        .map(|name| {
            let path = root.join(name);
            let original = if path.is_file() {
                Some(fs::read(&path)?)
            } else {
                None
            };
            Ok((path, original))
        })
        .collect::<Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    let mut created_files = Vec::new();
    let mut replaced_files = Vec::new();
    let mut created_directories = Vec::new();
    let result = (|| -> Result<()> {
        if !root_existed {
            fs::create_dir_all(&root)
                .with_context(|| format!("Failed to create {}", root.display()))?;
            created_directories.push(root.clone());
        }
        for (path, bytes) in files {
            if path.exists() {
                if update_paths.contains(&path) {
                    let original = fs::read(&path)
                        .with_context(|| format!("Failed to read {}", path.display()))?;
                    atomic_write_file(&path, &bytes)?;
                    replaced_files.push((path, original));
                }
                continue;
            }
            if let Some(parent) = path.parent() {
                create_directories_tracked(parent, &mut created_directories)?;
            }
            atomic_write_file(&path, &bytes)?;
            created_files.push(path);
        }
        if creates_source {
            create_directories_tracked(&source_directory, &mut created_directories)?;
        }
        if args.with.contains(&InitFeature::RobloxTs) {
            validate_roblox_ts_project(&root)?;
            let package_manager = project_package_manager(&root)?;
            run_checked(
                child_command(&package_manager)
                    .arg("install")
                    .current_dir(&root),
                &format!(
                    "{} install",
                    package_manager
                        .file_stem()
                        .and_then(OsStr::to_str)
                        .unwrap_or("package manager")
                ),
            )?;
        }
        if args.with.contains(&InitFeature::Git) {
            crate::project::version_control::set_up_git(&crate::cli::args::VcInitArgs {
                project_root: root.clone(),
                git_path: "git".to_string(),
                skip_git: false,
                remote: None,
                github: false,
                pretty: false,
            })?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        if git_was_absent {
            let _ = fs::remove_dir_all(root.join(".git"));
        }
        if node_modules_was_absent {
            let _ = fs::remove_dir_all(root.join("node_modules"));
        }
        for (path, original) in package_locks {
            let _ = match original {
                Some(original) => atomic_write_file(&path, &original),
                None => fs::remove_file(path).map_err(Into::into),
            };
        }
        for path in created_files.into_iter().rev() {
            let _ = fs::remove_file(path);
        }
        for (path, original) in replaced_files.into_iter().rev() {
            let _ = atomic_write_file(&path, &original);
        }
        created_directories.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
        for path in created_directories {
            let _ = fs::remove_dir(path);
        }
        return Err(error);
    }
    if shows_in_git {
        git_filter::show_stores(&root);
    }
    if starts_roblox_ts {
        compile_first(&root);
    }
    if baseplate {
        plan.create.push("instances/".to_string());
        store_baseplate(&root, &source_root)?;
    }
    if !holds_places {
        look_at_new_project(&root, &mut plan)?;
    }
    crate::emit_global_output(
        &serde_json::to_value(&plan)?,
        &format_init_plan("Initialized", &plan, true),
    )
}

/// Says how a project that builds nothing yet gets its place: from the place
/// and model files beside it, from Studio or as a new one.
pub(crate) fn files_to_import(loaded: &config::LoadedProject) -> Result<Option<String>> {
    let source_root = loaded.root.join(&loaded.project.source_root);
    if !loaded.project.tree.is_empty() || !service_directories(&source_root)?.is_empty() {
        return Ok(None);
    }
    let mut names = fs::read_dir(&loaded.root)?
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect::<Vec<_>>();
    names.sort();
    let of = |endings: &[&str]| {
        let mut names = names.iter().map(Path::new);
        let named = names.find(|name| path_extension_is(name, endings));
        named.map(path_word)
    };
    let place = of(&["rbxl", "rbxlx"])
        .map(|name| format!("`rbx pi {name}` makes project files of the place"));
    let model = of(&["rbxm", "rbxmx"])
        .map(|name| format!("`rbx bim Workspace --model {name}` puts the model into the project"));
    let notes = place.into_iter().chain(model).collect::<Vec<_>>();
    if notes.is_empty() {
        return Ok(Some(
            "Nothing in it yet: `rbx pl` takes the place that is open in Studio, `rbx init --with baseplate` starts a new one with floor, spawn and light"
                .to_string(),
        ));
    }
    Ok(Some(notes.join("\n")))
}

fn validate_init_output_types(files: &[(PathBuf, Vec<u8>)], source_directory: &Path) -> Result<()> {
    for (path, _) in files {
        if path.exists() && !path.is_file() {
            bail!("Initialization requires a file at {}", path.display());
        }
    }
    if source_directory.exists() && !source_directory.is_dir() {
        bail!(
            "Initialization requires a directory at {}",
            source_directory.display()
        );
    }
    Ok(())
}

fn format_init_plan(action: &str, plan: &InitPlan, completed: bool) -> String {
    let (create, update) = if completed {
        ("created", "updated")
    } else {
        ("create", "update")
    };
    let directories = plan.directories.iter().map(|path| format!("{path}/"));
    let created = plan.create.iter().cloned().chain(directories);
    let mut parts = vec![
        (create, created.collect::<Vec<_>>()),
        (update, plan.update.clone()),
    ];
    parts.retain(|(_, paths)| !paths.is_empty());
    if parts.is_empty() {
        parts.push(("kept", plan.keep.clone()));
    }
    let parts = parts
        .iter()
        .map(|(verb, paths)| format!("{verb} {}", format_init_paths(paths)));
    let parts = parts.collect::<Vec<_>>().join("; ");
    let converted = plan.rojo_project.as_deref().map_or(String::new(), |name| {
        format!(
            "\nGoes by {name}, which Rojo reads too: change the tree there{}",
            config::left_out_note(&plan.left_out)
        )
    });
    let mapped = match plan.mapped.is_empty() {
        true => String::new(),
        false => {
            let placed = plan.mapped.iter();
            let placed = placed.map(|(source, target)| format!("{source} as {target}"));
            format!("\nBuilds {}", placed.collect::<Vec<_>>().join(", "))
        }
    };
    let warning = plan
        .warning
        .as_deref()
        .map_or(String::new(), |warning| format!("\n{warning}"));
    format!(
        "{action} {}: {parts}{converted}{mapped}{warning}",
        plan.root.display(),
    )
}

/// The paths of a plan, with the agent guides as their folder.
fn format_init_paths(paths: &[String]) -> String {
    let guides = |path: &&String| path.starts_with("RENIUM/");
    let mut shown = (paths.iter())
        .filter(|path| !guides(path))
        .cloned()
        .collect::<Vec<_>>();
    if paths.iter().any(|path| guides(&path)) {
        shown.push("RENIUM/".to_string());
    }
    shown.join(", ")
}

fn project_package_manager(root: &Path) -> Result<PathBuf> {
    let locked = [
        ("pnpm-lock.yaml", "pnpm"),
        ("yarn.lock", "yarn"),
        ("bun.lock", "bun"),
        ("bun.lockb", "bun"),
        ("package-lock.json", "npm"),
    ]
    .into_iter()
    .find_map(|(lock, command)| root.join(lock).is_file().then_some(command));
    let requested = locked.map(str::to_string).or_else(|| {
        env::var("npm_config_user_agent")
            .ok()
            .and_then(|agent| agent.split('/').next().map(str::to_string))
            .filter(|manager| matches!(manager.as_str(), "npm" | "pnpm" | "yarn" | "bun"))
    });
    if let Some(manager) = requested {
        return find_command(&manager)
            .with_context(|| format!("{manager} is selected for this project but is not on PATH"));
    }
    ["npm", "pnpm", "yarn", "bun"]
        .into_iter()
        .find_map(find_command)
        .context("No supported package manager was found; install npm, pnpm, Yarn, or Bun")
}

fn validate_roblox_ts_project(root: &Path) -> Result<()> {
    let package = root.join("package.json");
    if !package_uses_roblox_ts(&package)? {
        bail!(
            "{} must declare roblox-ts in dependencies/devDependencies or expose an rbxtsc script before initialization can continue",
            package.display()
        );
    }
    let tsconfig = root.join("tsconfig.json");
    let value: Value = serde_json::from_slice(&fs::read(&tsconfig)?)
        .with_context(|| format!("Invalid {}", tsconfig.display()))?;
    if !value.is_object() {
        bail!("{} must contain a JSON object", tsconfig.display());
    }
    Ok(())
}

fn create_directories_tracked(path: &Path, created: &mut Vec<PathBuf>) -> Result<()> {
    let mut missing = Vec::new();
    let mut current = path;
    while !current.exists() {
        missing.push(current.to_path_buf());
        current = current
            .parent()
            .with_context(|| format!("{} has no existing parent", path.display()))?;
    }
    for directory in missing.into_iter().rev() {
        fs::create_dir(&directory)
            .with_context(|| format!("Failed to create {}", directory.display()))?;
        created.push(directory);
    }
    Ok(())
}

pub fn run_build(mut args: BuildArgs, global_project: Option<&Path>) -> Result<()> {
    crate::app::timing::set_quiet_timings(true);
    crate::set_global_stream_output(args.watch);
    let mut loaded = config::load_project(args.project.as_deref().or(global_project), None)?;
    args.leave_tools_to_the_team(&loaded);
    if let Some(Some(name)) = &args.plugin {
        if args.output.is_some() {
            bail!("--plugin NAME.rbxm and --output each name the file to write; pass one of them");
        }
        if name.is_absolute() {
            bail!("--plugin takes a name in Studio's Plugins folder; -o writes anywhere else");
        }
        args.output = Some(crate::app::setup::roblox_plugins_dir()?.join(name));
    }
    if let Some(target) = &mut args.target {
        let project = ProjectSourceArgs::at(&loaded.root);
        crate::bytecode::place_names(&project, std::slice::from_mut(target), false)?;
    }
    let output = args.output.clone().unwrap_or_else(|| {
        let name = loaded
            .project
            .name
            .as_deref()
            .map(safe_file_stem)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "place".to_string());
        let model =
            args.plugin.is_some() || args.target.is_some() || loaded.project.build_target.is_some();
        loaded
            .root
            .join("build")
            .join(format!("{name}.{}", if model { "rbxm" } else { "rbxl" }))
    });
    let output_extension = output
        .extension()
        .and_then(OsStr::to_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if args.plugin.is_some() && !matches!(output_extension.as_str(), "rbxm" | "rbxmx") {
        bail!("--plugin requires an .rbxm or .rbxmx output");
    }
    if !args.watch {
        build_once(&loaded, &args, &output, true, None)?;
        return Ok(());
    }
    crate::log_global(3, format_args!("Watching {}", loaded.root.display()));
    watch_build(&mut loaded, &args, &output)
}

pub fn run_doctor(args: DoctorArgs, global_project: Option<&Path>) -> Result<()> {
    let root = absolute_path(&args.root);
    let (result, bundle_project) =
        doctor_result(&root, args.project.as_deref().or(global_project))?;
    if let Some(bundle) = args.bundle {
        write_doctor_bundle(&bundle, &result, bundle_project.as_deref())?;
    }
    if args.json {
        crate::app::output::print_json_output(&result, false)?;
    } else {
        let text = result["checks"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|check| {
                let field = |name: &str| check.get(name).and_then(Value::as_str).unwrap_or("");
                let mut lines = vec![format!(
                    "{:<10} {:<18} {}",
                    field("status"),
                    field("name"),
                    field("detail")
                )];
                if let Some(action) = check.get("action").and_then(Value::as_str) {
                    lines.push(format!("{:<10} {:<18} {}", "", "", action));
                }
                lines
            })
            .chain(result["updateAvailable"].as_str().map(|version| {
                format!(
                    "{:<10} {:<18} {version} is available; run `rbx upd`",
                    "info", "update"
                )
            }))
            .collect::<Vec<_>>()
            .join("\n");
        crate::emit_global_output(&result, &text)?;
    }
    if result["ok"] != json!(true) {
        bail!("Renium doctor found errors");
    }
    Ok(())
}

pub(crate) fn doctor_result(
    root: &Path,
    explicit_project: Option<&Path>,
) -> Result<(Value, Option<PathBuf>)> {
    let mut checks = Vec::new();
    let project_marker_exists = project_marker_exists_from(root);
    let mut bundle_project = None;
    match config::load_project(explicit_project, Some(root)) {
        Ok(project) => {
            bundle_project = Some(project.path.clone());
            match config::stage_to_read(&project, None) {
                Ok(_) => {
                    checks.push(DoctorCheck {
                        name: "project".to_string(),
                        status: "ok",
                        detail: format!("{} compiles successfully", project.path.display()),
                        action: None,
                    });
                }
                Err(error) => checks.push(DoctorCheck {
                    name: "project".to_string(),
                    status: "error",
                    detail: format!("{error:#}"),
                    action: Some(
                        "Fix the reported project path or field, then run `rbx doctor` again"
                            .to_string(),
                    ),
                }),
            }
        }
        Err(error) => checks.push(DoctorCheck {
            name: "project".to_string(),
            status: if explicit_project.is_some() || project_marker_exists {
                "error"
            } else {
                "warn"
            },
            detail: format!("{error:#}"),
            action: Some(if explicit_project.is_some() {
                "Fix the project passed with --project, then run `rbx doctor` again".to_string()
            } else if project_marker_exists {
                "Fix the existing project file, then run `rbx doctor` again".to_string()
            } else {
                format!("Run `rbx init {}` or pass --project", path_word(root))
            }),
        }),
    }
    let config = config::load_merged_config(root);
    checks.push(match config {
        Ok(_) => DoctorCheck {
            name: "configuration".to_string(),
            status: "ok",
            detail: "Configuration scopes merge successfully".to_string(),
            action: None,
        },
        Err(error) => DoctorCheck {
            name: "configuration".to_string(),
            status: "error",
            detail: format!("{error:#}"),
            action: Some("Run `rbx config list --origins` to locate the invalid file".to_string()),
        },
    });
    for tool in ["git", "wally", "lune", "node", "rbxtsc"] {
        checks.push(match find_command(tool) {
            Some(path) => DoctorCheck {
                name: format!("tool:{tool}"),
                status: "ok",
                detail: path.display().to_string(),
                action: None,
            },
            None => DoctorCheck {
                name: format!("tool:{tool}"),
                status: if tool == "git" { "warn" } else { "optional" },
                detail: "Not found on PATH".to_string(),
                action: Some(tool_install_action(tool)),
            },
        });
    }
    let plugin = crate::app::setup::roblox_plugins_dir()
        .map(|dir| dir.join(crate::app::setup::PLUGIN_ASSET_NAME));
    checks.push(match plugin {
        Ok(path) if path.is_file() => match fs::read(&path)
            .with_context(|| format!("Failed to read {}", path.display()))
            .and_then(|bytes| crate::app::setup::validate_rbxm(&bytes))
        {
            Ok(()) => DoctorCheck {
                name: "studioPlugin".to_string(),
                status: "ok",
                detail: format!(
                    "{} matches Renium {}",
                    path.display(),
                    crate::app::build::VERSION
                ),
                action: None,
            },
            Err(error) => DoctorCheck {
                name: "studioPlugin".to_string(),
                status: "error",
                detail: format!("{error:#}"),
                action: Some("Run `rbx setup` to repair the Studio plugin".to_string()),
            },
        },
        Ok(path) => DoctorCheck {
            name: "studioPlugin".to_string(),
            status: "warn",
            detail: format!("Not installed at {}", path.display()),
            action: Some("Run `rbx setup`".to_string()),
        },
        Err(error) => DoctorCheck {
            name: "studioPlugin".to_string(),
            status: "optional",
            detail: format!("{error:#}"),
            action: None,
        },
    });
    let daemons = read_daemon_discoveries()?;
    let live_count = daemons
        .iter()
        .filter(|(_, daemon)| daemon.is_running())
        .count();
    checks.push(DoctorCheck {
        name: "daemon".to_string(),
        status: if live_count > 0 { "ok" } else { "warn" },
        detail: format!("{live_count} running, {} discovery file(s)", daemons.len()),
        action: (live_count == 0).then(|| "Run `rbx bd` or start Renium in VS Code".to_string()),
    });
    if cfg!(windows)
        && let Ok(current) = crate::system::files::resolved_current_executable()
    {
        let directories = env::var_os("PATH")
            .map(|path| env::split_paths(&path).collect::<Vec<_>>())
            .unwrap_or_default();
        checks.push(rbx_launcher_check(&stale_rbx_copies(directories, &current)));
    }
    let status = crate::daemon::try_scoped_daemon_control_request(
        crate::automation::op::STUDIO_STATUS,
        root,
        json!({"bridgeWaitSeconds": 1.0}),
    )
    .ok()
    .flatten()
    .unwrap_or_default();
    for studio in status["clients"].as_array().into_iter().flatten() {
        if let Some(outdated) = studio["outdated"].as_str() {
            checks.push(DoctorCheck {
                name: "studio".to_string(),
                status: "warn",
                detail: outdated.to_string(),
                action: None,
            });
        }
    }
    let native = status.get("nativeOperations").cloned();
    if let Some(rows) = native
        .as_ref()
        .and_then(|report| report["operations"].as_array())
    {
        for row in rows {
            checks.push(DoctorCheck {
                name: format!("native:{}", row["operation"].as_str().unwrap_or("unknown")),
                status: match row["verdict"].as_str() {
                    Some("native") => "ok",
                    Some("degraded") => "warn",
                    _ => "optional",
                },
                detail: row["reason"].as_str().unwrap_or_default().to_string(),
                action: (row["verdict"] != "native")
                    .then(|| row["fallback"].as_str().unwrap_or_default().to_string()),
            });
        }
    }
    let mut result = json!({
        "ok": checks.iter().all(|check| check.status != "error"),
        "version": crate::app::build::VERSION,
        "gitHash": crate::app::build::GIT_HASH,
        "root": root,
        "checks": checks,
        "nativeOperations": native,
    });
    if let Some(version) = crate::app::update::cached_available_update() {
        result["updateAvailable"] = json!(version);
    }
    Ok((result, bundle_project))
}

fn rbx_launcher_check(stale: &[PathBuf]) -> DoctorCheck {
    if stale.is_empty() {
        return DoctorCheck {
            name: "rbxLauncher".to_string(),
            status: "ok",
            detail: "No stale rbx.exe on PATH".to_string(),
            action: None,
        };
    }
    DoctorCheck {
        name: "rbxLauncher".to_string(),
        status: "warn",
        detail: format!(
            "rbx.exe on PATH runs a different Renium build than this one: {}",
            stale
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        action: Some(
            "Delete the stale copies, then run `renium upd` or the installer to recreate rbx.exe"
                .to_string(),
        ),
    }
}

fn stale_rbx_copies(directories: Vec<PathBuf>, current: &Path) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    let mut current_bytes = None;
    directories
        .into_iter()
        .map(|directory| directory.join("rbx.exe"))
        .filter(|candidate| {
            candidate.is_file()
                && seen.insert(fs::canonicalize(candidate).unwrap_or_else(|_| candidate.clone()))
                && !same_file::is_same_file(candidate, current).unwrap_or(false)
        })
        .filter(|candidate| {
            fs::read(candidate).is_ok_and(|bytes| {
                memchr::memmem::find(&bytes, b"RENIUM_AGENT_CLI").is_some()
                    && current_bytes
                        .get_or_insert_with(|| fs::read(current).ok())
                        .as_deref()
                        != Some(bytes.as_slice())
            })
        })
        .collect()
}

fn project_marker_exists_from(start: &Path) -> bool {
    let mut current = if start.is_file() {
        start
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    } else {
        start.to_path_buf()
    };
    loop {
        if current.join(PROJECT_FILE_NAME).is_file()
            || current.join(config::PROJECT_JSON_FILE_NAME).is_file()
        {
            return true;
        }
        if !current.pop() {
            return false;
        }
    }
}

pub fn run_docs(args: DocsArgs) -> Result<()> {
    let mut topic = args.topic.join(" ");
    if topic.is_empty() && args.serve {
        topic = "readme".into();
    }
    let text = docs_topic(&topic, |topic| {
        crate::cloud::docs::lookup(topic, &crate::cloud::docs::library()?)
    })?;
    if !args.serve {
        return crate::emit_global_output(
            &json!({
                "ok": true,
                "topic": (!topic.is_empty()).then_some(&topic),
                "text": text,
            }),
            &text,
        );
    }
    let listener = TcpListener::bind(("127.0.0.1", args.port))
        .context("Failed to start the documentation server")?;
    let address = listener.local_addr()?;
    println!("Renium docs: http://{address}");
    let html = format!(
        "<!doctype html><meta charset=utf-8><title>Renium docs</title><style>body{{font:15px/1.55 system-ui;max-width:1000px;margin:3rem auto;padding:0 1rem;color:#ddd;background:#181818}}pre{{white-space:pre-wrap}}</style><pre>{}</pre>",
        html_escape(&text)
    );
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        html.len(),
        html
    );
    serve_page(&listener, response.as_bytes(), Duration::from_secs(2));
    Ok(())
}

/// Answers each visitor with `response` and outlives them: one that resets its
/// connection, sends nothing for `patience` or stops reading costs only its
/// own answer.
fn serve_page(listener: &TcpListener, response: &[u8], patience: Duration) {
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else {
            thread::sleep(Duration::from_millis(50));
            continue;
        };
        let _ = stream.set_read_timeout(Some(patience));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        let mut request = [0u8; 4096];
        let _ = stream.read(&mut request);
        let _ = stream.write_all(response);
    }
}

pub fn run_daemon(args: DaemonArgs) -> Result<()> {
    match args.command {
        DaemonCommand::List => {
            let values = daemon_status_values(None)?;
            let text = daemon_status_text(&values);
            crate::emit_global_output(&json!({ "daemons": values }), &text)
        }
        DaemonCommand::Status(target) => {
            let name = target.name();
            let values = daemon_status_values((!target.all).then_some(name.as_str()))?;
            if target.all {
                let text = daemon_status_text(&values);
                return crate::emit_global_output(&json!({ "daemons": values }), &text);
            }
            let Some(value) = values.into_iter().next() else {
                bail!("No daemon named '{name}' was found");
            };
            let text = daemon_status_text(std::slice::from_ref(&value));
            crate::emit_global_output(&value, &text)
        }
        DaemonCommand::Stop(target) => {
            if target.all {
                stop_all_daemons(target.force)
            } else {
                let name = target.name();
                let detail = stop_named_daemon(&name, target.force)?;
                crate::emit_global_output(
                    &json!({
                        "ok": true,
                        "stopped": [name],
                        "detail": detail,
                    }),
                    &detail,
                )
            }
        }
        DaemonCommand::Clean => {
            let mut removed = Vec::new();
            for (path, daemon) in read_daemon_discoveries()? {
                if !daemon.is_running() {
                    crate::daemon::retire_daemon_record(&path)
                        .with_context(|| format!("Failed to remove {}", path.display()))?;
                    removed.push(path);
                }
            }
            crate::emit_global_output(
                &json!({ "ok": true, "removed": removed }),
                &format!("Removed {} stale daemon discovery file(s)", removed.len()),
            )
        }
    }
}

fn daemon_status_text(values: &[Value]) -> String {
    if values.is_empty() {
        return "No Renium daemons found".to_string();
    }
    values
        .iter()
        .map(|value| {
            format!(
                "{} pid={} alive={} responsive={} {}:{}{}",
                value
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown"),
                value.get("pid").and_then(Value::as_u64).unwrap_or(0),
                value.get("alive").and_then(Value::as_bool).unwrap_or(false),
                value
                    .get("responsive")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                value
                    .get("host")
                    .and_then(Value::as_str)
                    .unwrap_or("127.0.0.1"),
                value
                    .get("controlPort")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                ["active", "gates"]
                    .into_iter()
                    .filter(|k| value[*k].as_array().is_some_and(|a| !a.is_empty()))
                    .map(|k| format!(" {k}={}", value[k]))
                    .collect::<String>()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn run_studio(args: StudioArgs, global_project: Option<&Path>) -> Result<()> {
    let project = args.project.as_deref().or(global_project);
    let (place, file) = studio_target(args.file.as_deref(), project)?;
    let project_file = match place {
        Some(_) => (config::try_resolve_project_path(project, None).ok()).flatten(),
        None => None,
    };
    let in_project = project_file.is_some();
    let start = project_file
        .as_deref()
        .and_then(Path::parent)
        .or(project)
        .unwrap_or(Path::new("."));
    let open =
        |place: &StudioPlace, check: bool| open_place(place, project, in_project, check, start);
    if !args.check {
        #[cfg(windows)]
        let _expected = place.is_none().then(windows_launch::expect_start);
        // A Studio opened for a daemon other than the default one connects to
        // the default ports first. That daemon runs before the launch and is
        // told the Studio's pid after it, so it can bring the window over;
        // the default daemon is neither started nor asked.
        if !crate::daemon::is_default_daemon() {
            let _ = crate::daemon::daemon_control_request(
                crate::automation::op::CAP,
                None,
                json!({}),
                false,
            );
        }
        let opened = place.as_ref().map(|place| open(place, false)).transpose()?;
        let remember = opened.is_none();
        let mut result = match opened {
            Some(result) => result,
            None => launch_studio(
                file.as_deref(),
                project,
                Kind::asked().unwrap_or_default(),
                true,
            )?,
        };
        if remember {
            remember_launched_place(project, &result);
        }
        crate::automation::commands::has_the_window(&result)?;
        if !args.no_wait {
            crate::automation::commands::wait_for_launched_studio(
                project,
                &mut result,
                crate::automation::presence::DEFAULT_WAIT_SECONDS,
            )?;
            crate::automation::commands::send_lost_work(project, &mut result);
        }
        let text = crate::automation::commands::opened_text(&result);
        return crate::emit_global_output(&result, &text);
    }
    let (executable, _) = renium::opener(Kind::asked().unwrap_or_default())?;
    if let Some(place) = &place {
        let answer = open(place, true)?;
        let target = &answer["target"];
        let text = format!(
            "Would open {} with {}{}",
            crate::automation::commands::target_name(target),
            executable.display(),
            crate::automation::commands::open_status_line(&answer)
        );
        let mut result = json!({ "ok": true, "executable": executable, "target": target });
        if let Some(daemon) = answer.get("daemon") {
            result["daemon"] = daemon.clone();
        }
        return crate::emit_global_output(&result, &text);
    }
    let file = resolve_studio_file(file.as_deref(), project, false)?;
    let Some(file) = file else {
        let result = json!({
            "ok": false,
            "resolvable": false,
            "executable": executable,
            "file": Value::Null,
        });
        crate::emit_global_output(
            &result,
            "Studio is installed, but no Studio file can be resolved",
        )?;
        bail!("No Studio file exists and --check does not build one");
    };
    let result = json!({
        "ok": true,
        "executable": executable,
        "file": file,
        "exists": file.is_file(),
    });
    let text = format!(
        "Would open {} with {}",
        file.display(),
        executable.display()
    );
    crate::emit_global_output(&result, &text)
}

/// A published place `so` was given, with its ids and what `rbx ro` would
/// ask the daemon for it.
struct StudioPlace {
    parameters: Value,
    ids: (Option<i64>, i64),
}

/// What `so` was given: a published place, asked for with the place pin as
/// `rbx ro` asks, or a file. Without an argument both are `None` and `so`
/// opens what it always opened, whatever the pin.
fn studio_target(
    argument: Option<&Path>,
    project: Option<&Path>,
) -> Result<(Option<StudioPlace>, Option<PathBuf>)> {
    let Some(argument) = argument else {
        return Ok((None, None));
    };
    let Some(ids) = crate::automation::published_argument(argument, argument.is_file())? else {
        return Ok((None, Some(argument.to_path_buf())));
    };
    let parameters = json!({
        "place": argument.to_string_lossy(),
        "pin": crate::automation::commands::place_pin(project),
        "persistentPin": crate::app::context::persistent_place_selector(),
        "studio": Kind::asked().unwrap_or_default(),
    });
    Ok((Some(StudioPlace { parameters, ids }), None))
}

/// Opens, or with `check` names, the published place `so` was given. Inside
/// a project the daemon opens it as `rbx ro` does, and a check answers as
/// `rbx ro --check` does; otherwise the universe comes from the argument or
/// the files at `start`, and a Studio that has the place open is reused.
fn open_place(
    place: &StudioPlace,
    project: Option<&Path>,
    in_project: bool,
    check: bool,
    start: &Path,
) -> Result<Value> {
    open_place_with(
        place,
        project,
        in_project,
        check,
        start,
        &mut crate::automation::lookup_universe_for_place,
    )
}

fn open_place_with(
    place: &StudioPlace,
    project: Option<&Path>,
    in_project: bool,
    check: bool,
    start: &Path,
    lookup: &mut dyn FnMut(i64) -> Result<i64>,
) -> Result<Value> {
    let mut parameters = place.parameters.clone();
    parameters["check"] = json!(check);
    if in_project && check {
        return crate::automation::commands::reopen_check_with(project, parameters, lookup);
    }
    if in_project {
        return crate::automation::commands::daemon_result(
            crate::automation::op::STUDIO_OPEN,
            project,
            parameters,
            true,
            None,
        );
    }
    let (game_id, place_id) = place.ids;
    let (game_id, from_lookup) =
        match game_id.or_else(|| crate::automation::stored_universe(start, place_id)) {
            Some(game_id) => (game_id, false),
            None => match lookup(place_id) {
                Ok(game_id) if game_id > 0 => (game_id, true),
                Ok(game_id) => {
                    return Err(crate::automation::unknown_universe_error(
                        place_id,
                        "",
                        &anyhow::anyhow!("Roblox returned invalid universe id {game_id}"),
                    ));
                }
                Err(error) => {
                    return Err(crate::automation::unknown_universe_error(
                        place_id, "", &error,
                    ));
                }
            },
        };
    if check {
        return Ok(json!({ "ok": true, "target": { "gameId": game_id, "placeId": place_id } }));
    }
    if from_lookup && start.join(".renium").is_dir() {
        let open = crate::automation::OpenStudio {
            target: StudioReopenTarget {
                file: None,
                game_id: Some(game_id),
                place_id: Some(place_id),
            },
            studio: Kind::named(&place.parameters).unwrap_or_default(),
            pid: None,
        };
        let _ = crate::automation::write_studio_target_for_root(start, &open);
    }
    match running_published_studio(game_id, place_id) {
        Some(running) => Ok(running),
        None => launch_published_studio(
            game_id,
            place_id,
            Kind::named(&place.parameters).unwrap_or_default(),
        ),
    }
}

/// The Studio that has this published place open, as a running daemon sees
/// it and `rbx ro` matches it, or the one still starting on it; no daemon
/// starts for the question.
fn running_published_studio(game_id: i64, place_id: i64) -> Option<Value> {
    let studios =
        crate::daemon::try_daemon_control_request(crate::automation::op::STUDIOS, json!({}))
            .ok()
            .flatten();
    let clients = studios
        .as_ref()
        .and_then(|studios| studios["clients"].as_array())
        .map_or(&[][..], Vec::as_slice);
    if let Some(open) = connected_published_studio(clients, game_id, place_id) {
        return Some(open);
    }
    if let Some(starting) = starting_published_studio(game_id, place_id, clients) {
        return Some(starting);
    }
    None
}

fn connected_published_studio(clients: &[Value], game_id: i64, place_id: i64) -> Option<Value> {
    let client = clients.iter().find(|client| {
        client["role"] == "edit"
            && client.get("localFile").is_none()
            && client["gameId"] == game_id
            && client["placeId"] == place_id
    })?;
    Some(json!({
        "ok": true,
        "alreadyOpen": true,
        "pid": client.get("pid")?,
        "runtimeId": client["runtimeId"],
        "gameId": game_id,
        "placeId": place_id,
    }))
}

#[cfg(test)]
mod studio_place_tests {
    use super::*;

    #[test]
    fn so_opens_a_place_through_the_daemon_in_a_project_and_directly_outside_one() {
        let outside = crate::tests::support::temp_dir("so-place");
        let target = |argument: Option<&str>, pin: Option<&str>| {
            let _selection = crate::app::context::select_automation_for_thread(
                None,
                PathBuf::new(),
                pin.map(str::to_string),
            );
            studio_target(argument.map(Path::new), Some(outside.as_path())).unwrap()
        };
        let place = |argument: &str, pin: Option<&str>| target(Some(argument), pin).0.unwrap();
        let pin_file = outside.join("Pinned.rbxl");
        std::fs::write(&pin_file, []).unwrap();
        for pin in [
            Some(pin_file.display().to_string()),
            Some("777".into()),
            Some("10:5".into()),
            None,
        ] {
            assert!(
                matches!(target(None, pin.as_deref()), (None, None)),
                "a bare so opens what it always opened, whatever the pin {pin:?}"
            );
        }
        let (by_file, file) = target(Some(&pin_file.display().to_string()), Some("10:5"));
        assert!(by_file.is_none() && file.is_some_and(|file| file.ends_with("Pinned.rbxl")));
        assert_eq!(
            place("4567:123", Some("10:123")).parameters,
            json!({ "place": "4567:123", "pin": "10:123", "persistentPin": null, "studio": "usual" })
        );
        crate::daemon::TEST_DAEMON.set(Some(|operation, parameters| {
            if operation != crate::automation::op::STUDIOS {
                return parameters.clone();
            }
            let client = |role: &str, place: i64, pid: u32| {
                json!({ "role": role, "gameId": 10, "placeId": place, "pid": pid, "runtimeId": format!("r{pid}") })
            };
            let mut local = client("edit", 123, 1);
            local["localFile"] = json!("E:/copy.rbxl");
            json!({ "clients": [local, client("server", 123, 2), client("edit", 321, 3), client("edit", 123, 4)] })
        }));
        let asked = [
            open_place(&place("123", Some("10:123")), None, true, false, &outside).unwrap(),
            open_place(&place("123", None), None, true, true, &outside).unwrap(),
        ];
        let opened = open_place(&place("10:123", None), None, false, false, &outside).unwrap();
        TEST_STUDIO_WINDOWS.set(Some(|| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs();
            let line =
                |place: i64| format!("RobloxStudioBeta.exe --placeId {place} --universeId 10");
            let file = std::env::temp_dir().join("My Place.rbxl");
            let by_file = format!("RobloxStudioBeta.exe \"{}\"", file.display());
            vec![
                (3, line(555), Some(now)),
                (77, line(556), Some(now)),
                (78, by_file, Some(now)),
            ]
        }));
        let starting = [555, 556].map(|place| running_published_studio(10, place));
        let on_file = StudioReopenTarget {
            file: Some(std::env::temp_dir().join("My Place.rbxl")),
            game_id: None,
            place_id: None,
        };
        assert_eq!(
            place_windows(Some(&on_file), &outside, "", &[], &studio_windows()),
            (vec![78], vec![3, 77])
        );
        TEST_STUDIO_WINDOWS.set(None);
        assert_eq!(
            starting,
            [
                None,
                Some(
                    json!({ "ok": true, "alreadyOpen": true, "pid": 77, "gameId": 10, "placeId": 556 })
                ),
            ],
            "a window the daemon shows connected with another place has moved on"
        );
        crate::daemon::TEST_DAEMON.set(Some(|_, _| Value::Null));
        let project = outside.join("main");
        std::fs::create_dir_all(project.join("src")).unwrap();
        std::fs::write(
            project.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"sourceRoot":"src","tree":{}}"#,
        )
        .unwrap();
        let checked = |argument: &str, in_project: bool| {
            let _selection = crate::app::context::select_automation_for_thread(
                None,
                project.join("renium.project.jsonc"),
                None,
            );
            let (project, start) = match in_project {
                true => (Some(project.as_path()), project.as_path()),
                false => (None, outside.as_path()),
            };
            let mut missing = |id: i64| anyhow::bail!("Roblox returned no universe for place {id}");
            open_place_with(
                &place(argument, None),
                project,
                in_project,
                true,
                start,
                &mut missing,
            )
            .map(|answer| answer["target"].clone())
            .map_err(|error| error.to_string())
        };
        let mut answers = vec![checked("123", false), checked("123", true)];
        let remembered = crate::automation::OpenStudio {
            target: StudioReopenTarget {
                file: None,
                game_id: Some(4567),
                place_id: Some(999),
            },
            studio: Kind::Usual,
            pid: None,
        };
        for folder in [&outside, &project] {
            crate::automation::write_studio_target_for_root(folder, &remembered).unwrap();
        }
        answers.extend([checked("999", false), checked("999", true)]);
        let experience = |game: i64, place: Value| {
            let manifest = json!({ "gameId": game, "places": { "main": place } });
            std::fs::write(outside.join("renium.experience.json"), manifest.to_string()).unwrap();
        };
        experience(77, json!({ "root": "main", "placeId": 5 }));
        answers.push(checked("123", false));
        experience(77, json!({ "root": "main", "placeId": 123 }));
        answers.extend([checked("123", false), checked("123", true)]);
        experience(0, json!({ "root": "main", "placeId": 888 }));
        let mut looked_up = 0usize;
        let resolved = open_place_with(
            &place("888", None),
            None,
            false,
            true,
            outside.as_path(),
            &mut |id| {
                looked_up += 1;
                assert_eq!(id, 888);
                Ok(4242)
            },
        )
        .unwrap();
        assert_eq!(looked_up, 1);
        assert_eq!(
            resolved["target"],
            json!({ "gameId": 4242, "placeId": 888 })
        );
        crate::daemon::TEST_DAEMON.set(None);
        assert_eq!(
            asked,
            [
                json!({ "place": "123", "pin": "10:123", "persistentPin": null, "studio": "usual", "check": false }),
                json!({ "place": "123", "pin": null, "persistentPin": null, "studio": "usual", "check": true }),
            ]
        );
        assert_eq!(
            opened,
            json!({ "ok": true, "alreadyOpen": true, "pid": 4, "runtimeId": "r4", "gameId": 10, "placeId": 123 })
        );
        let refusal = Err(
            "Renium does not know the universe of place 123 (Roblox returned no universe for place 123); pass UNIVERSE_ID:123."
                .to_string(),
        );
        let expected = |game: i64, place: i64| Ok(json!({ "gameId": game, "placeId": place }));
        assert_eq!(
            answers,
            [
                refusal.clone(),
                refusal.clone(),
                expected(4567, 999),
                expected(4567, 999),
                refusal,
                expected(77, 123),
                expected(77, 123),
            ]
        );
    }
}

/// Opens a place and answers what every launch does.
pub(crate) fn open_with(
    (executable, studio): (PathBuf, Kind),
    target: &StudioReopenTarget,
) -> Result<Value> {
    crate::daemon::shortage::before_studio();
    let mut result = json!({ "ok": true, "executable": executable, "studio": studio });
    let left = headless::left_behind(target);
    let (mut back, mut aside) = (None, None);
    let pid = if matches!(studio, Kind::Headless | Kind::Renium) {
        refuse_test_launch()?;
        // Its engine takes turns at the sign-in by itself, elsewhere also with
        // the usual Studio.
        #[cfg(target_os = "linux")]
        let _turn = launch_turn()?;
        if studio == Kind::Headless {
            let changes = left.changes(target);
            let changes = changes.as_deref();
            let pid = headless::open(&executable, target, changes, expect_launched_studio)?;
            back = changes.map(|_| pid);
            pid
        } else {
            let pid = renium::open(&executable, target)?;
            expect_launched_studio(pid);
            pid
        }
    } else {
        let id = |id: Option<i64>| id.unwrap_or_default().to_string();
        let (place, game) = (id(target.place_id), id(target.game_id));
        let published = [
            "--task",
            "EditPlace",
            "--placeId",
            &place,
            "--universeId",
            &game,
        ]
        .map(OsStr::new);
        refuse_test_launch()?;
        let pid = match target.file.as_deref() {
            Some(file) => {
                let name = file.file_stem().and_then(OsStr::to_str);
                let saved = fs::metadata(file).and_then(|file| file.modified()).ok();
                aside = name.and_then(|name| set_aside_recovery_files(name, saved));
                spawn_studio(&executable, &[file.as_os_str()])?
            }
            None => {
                aside = set_aside_recovery_files(&place, None);
                spawn_studio(&executable, &published)?
            }
        };
        expect_launched_studio(pid);
        pid
    };
    result["pid"] = json!(pid);
    let told = left.tell(back).into_iter().chain(aside);
    let told = told.collect::<Vec<_>>().join(" ");
    if !told.is_empty() {
        result["note"] = json!(told);
    }
    Ok(result)
}

/// `sweep_orphans` asks the daemon to close the place's orphaned test windows
/// first (macOS); the daemon's own Studio-open handler does that itself and
/// passes false, since it cannot send a request to itself.
pub fn launch_studio(
    file: Option<&Path>,
    project: Option<&Path>,
    studio: Kind,
    sweep_orphans: bool,
) -> Result<Value> {
    #[cfg(not(target_os = "macos"))]
    let _ = sweep_orphans;
    refuse_test_launch()?;
    let file = resolve_studio_file(file, project, true)?
        .context("No Studio file exists and one could not be built")?;
    let place = fs::canonicalize(&file).unwrap_or_else(|_| file.clone());
    let _turn = place_turn(&file_target(&place))?;
    if let Some(pid) = studio_pid_with_file_open(&file) {
        return Ok(json!({
            "ok": true,
            "alreadyOpen": true,
            "pid": pid,
            "file": file,
            "exists": file.is_file(),
        }));
    }
    let opener = renium::opener(studio)?;
    #[cfg(target_os = "macos")]
    let closed_orphans = if sweep_orphans {
        close_orphaned_test_windows(&file)
    } else {
        Vec::new()
    };
    let mut result = open_with(opener, &file_target(&file))?;
    result["file"] = json!(file);
    result["exists"] = json!(file.is_file());
    #[cfg(target_os = "macos")]
    if !closed_orphans.is_empty() {
        result["closedOrphans"] = json!(closed_orphans);
    }
    Ok(result)
}

/// Studio on macOS opens a window launched beside a running test server as a
/// client of that test, so an Edit window cannot come up while the orphaned
/// server and clients of this place are still running: the daemon closes them
/// first, as `rbx play --kill-orphans` would, and the launch waits for their
/// processes to exit.
#[cfg(target_os = "macos")]
fn close_orphaned_test_windows(file: &Path) -> Vec<u32> {
    let Ok(result) = crate::daemon::daemon_control_request(
        crate::automation::op::STUDIOS,
        None,
        json!({ "killOrphans": true, "place": file.to_string_lossy() }),
        false,
    ) else {
        return Vec::new();
    };
    let closed = result["closed"]
        .as_array()
        .map(|closed| {
            closed
                .iter()
                .filter_map(|pid| pid.as_u64().and_then(|pid| u32::try_from(pid).ok()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if closed.is_empty() {
        return closed;
    }
    crate::log_global(
        4,
        format_args!(
            "[renium] closed orphaned test windows before opening {}: {closed:?}",
            file.display()
        ),
    );
    wait_for_studio_processes_to_exit(&closed);
    closed
}

/// Closed test windows take a moment to leave the process list; a launch that
/// follows at once would otherwise still find them.
#[cfg(target_os = "macos")]
pub(crate) fn wait_for_studio_processes_to_exit(pids: &[u32]) {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(10) {
        let running = crate::studio::diagnosis::studio_process_ids();
        if !pids.iter().any(|pid| running.contains(pid)) {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// The ports the Studio plugin connects to unless a setting or a redirect
/// says otherwise.
const DEFAULT_BRIDGE_PORTS: [u16; 2] = [8781, 8782];

/// In a daemon on other bridge ports than the plugin's default: brings over a
/// Studio launched for this daemon, which connects to the default ports first.
/// The daemon also uses the time until the Studio connects; a CLI process tells
/// the daemon it works with.
pub(crate) fn expect_launched_studio(pid: u32) {
    let Some(ports) = crate::studio::bridge::daemon_bridge_ports() else {
        if let Err(error) = crate::daemon::daemon_control_request(
            crate::automation::op::STUDIOS,
            None,
            json!({ "launched": pid, "waitSeconds": 0 }),
            false,
        ) {
            crate::log_global(
                2,
                format_args!(
                    "[renium] the daemon could not be told about launched Studio {pid}: {error:#}"
                ),
            );
        }
        return;
    };
    thread::spawn(move || crate::studio::native::serializer::search_ahead(pid));
    if ports != DEFAULT_BRIDGE_PORTS {
        crate::studio::bridge::forward_launched_studio(pid, ports, &DEFAULT_BRIDGE_PORTS);
    }
}

/// Tells the daemon of an open Studio that a command of its own started without
/// a window: that command may have been ended before it said so.
pub(crate) fn expect_cut_off_studio(pid: u32) {
    if headless::of(pid).is_some_and(|session| session.is_own()) {
        expect_launched_studio(pid);
    }
}

/// Where the turns that Studios take at their launch are.
fn launch_dir() -> Result<PathBuf> {
    Ok(crate::app::update::user_data_dir()?.join("launches"))
}

/// Takes the turn `name` that all Renium processes share and that lasts until
/// the file is dropped; None while another one has it.
fn take_turn(dir: &Path, name: &str) -> Result<Option<fs::File>> {
    fs::create_dir_all(dir)?;
    let lock = fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(name))?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(fs::TryLockError::WouldBlock) => Ok(None),
        Err(fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

/// Every Edit window saves its place for the server of a test to the same
/// file. A test that starts before that server has opened it would give it the
/// other place, so the tests of several Studios start one after the other.
pub(crate) fn test_server_turn(wait: PollWait<'_>) -> Result<fs::File> {
    let why = "Waiting for the test of another Studio to start: Studio opens the server of every test from the same file";
    wait_for_turn(&launch_dir()?, "test-server.lock", why, wait)
}

/// The turn to open a place, for as long as that takes: whoever wants to open
/// the same one meanwhile then finds it open.
pub(crate) fn place_turn(target: &StudioReopenTarget) -> Result<fs::File> {
    let place = serde_json::to_vec(target)?;
    let name = format!(
        "place-{}.lock",
        &crate::system::files::sha256_hex(&place)[..8]
    );
    let why = "Waiting for another command that is opening this place";
    wait_for_turn(&launch_dir()?, &name, why, &thread::sleep)
}

fn wait_for_turn(dir: &Path, name: &str, why: &str, wait: PollWait<'_>) -> Result<fs::File> {
    let mut note = WaitNote::new();
    loop {
        if let Some(turn) = take_turn(dir, name)? {
            return Ok(turn);
        }
        note.tell(|| why.to_owned());
        wait(Duration::from_millis(50));
    }
}

/// The place `rbx so` opened becomes the project's remembered Studio target,
/// so an unpinned command and `rbx ro` select that window among several.
fn remember_launched_place(project: Option<&Path>, result: &Value) {
    let Some(file) = result.get("file").and_then(Value::as_str) else {
        return;
    };
    let Ok(Some(loaded)) = config::try_load_project(project, None) else {
        return;
    };
    let open = crate::automation::OpenStudio::that_opened(file_target(Path::new(file)), result);
    let _ = crate::automation::write_studio_target_for_root(&loaded.root, &open);
}

pub(crate) fn file_target(file: &Path) -> StudioReopenTarget {
    StudioReopenTarget {
        file: Some(file.to_path_buf()),
        game_id: None,
        place_id: None,
    }
}

/// The Studio process that already has this place file open, so a repeated
/// `so` reuses it instead of opening a second window on the same file.
pub(crate) fn studio_pid_with_file_open(file: &Path) -> Option<u32> {
    window_on(&file_target(file), &[])
}

fn window_on(target: &StudioReopenTarget, clients: &[Value]) -> Option<u32> {
    let (on, _) = place_windows(Some(target), Path::new("."), "", clients, &studio_windows());
    on.first().copied()
}

pub fn launch_published_studio(game_id: i64, place_id: i64, studio: Kind) -> Result<Value> {
    if game_id <= 0 || place_id <= 0 {
        bail!("Published Studio places require positive universe and place IDs");
    }
    let target = StudioReopenTarget {
        file: None,
        game_id: Some(game_id),
        place_id: Some(place_id),
    };
    let mut result = open_with(renium::opener(studio)?, &target)?;
    result["gameId"] = json!(game_id);
    result["placeId"] = json!(place_id);
    Ok(result)
}

/// A Studio window: its pid, its command line and, when that names a place,
/// its start in Unix seconds.
pub(crate) type StudioWindow = (u32, String, Option<u64>);

/// A test's stand-in for the Studio windows.
#[cfg(test)]
type StudioWindows = fn() -> Vec<StudioWindow>;

#[cfg(test)]
thread_local! {
    /// The Studio-window stand-in of this test thread.
    pub(crate) static TEST_STUDIO_WINDOWS: std::cell::Cell<Option<StudioWindows>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
thread_local! {
    /// The Studios of `TEST_STUDIO_WINDOWS` that another daemon serves.
    pub(crate) static TEST_SERVED_BY_OTHERS: std::cell::Cell<&'static [u32]> =
        const { std::cell::Cell::new(&[]) };
}

/// Whether the plugin of a Studio is connected to one of these `ports` of other
/// daemons, with which it stays. One that a named daemon has just opened goes
/// to the default ports first and is sent on.
fn is_served_on(pid: u32, ports: &LazyCell<Vec<u16>>) -> bool {
    #[cfg(test)]
    if TEST_STUDIO_WINDOWS.get().is_some() {
        return TEST_SERVED_BY_OTHERS.get().contains(&pid);
    }
    let connected = crate::daemon::transport::ports_connected_from(pid);
    let mut of_others = connected.iter().filter(|port| ports.contains(port));
    of_others.any(|port| !DEFAULT_BRIDGE_PORTS.contains(port) || !is_new(pid))
}

/// Why commands here cannot have the open Studio `pid`: another daemon serves
/// it, or one with a name started it, for which its plugin also waits once that
/// has ended.
pub(crate) fn works_elsewhere(pid: u32) -> Option<String> {
    let session = headless::of(pid);
    if session.as_ref().is_some_and(headless::Session::is_own) {
        return None;
    }
    let ports = LazyCell::new(crate::daemon::bridge_ports_of_other_daemons as fn() -> _);
    let named = session.and_then(|session| session.daemon());
    let named = named.filter(|name| !name.is_empty());
    if named.is_none() && !is_served_on(pid, &ports) {
        return None;
    }
    let connected = crate::daemon::transport::ports_connected_from(pid);
    let serves = |daemon: &DaemonDiscovery| {
        let ports = &daemon.bridge_ports;
        daemon.is_running() && ports.iter().any(|port| connected.contains(port))
    };
    let serving = || {
        let daemons = read_daemon_discoveries().unwrap_or_default().into_iter();
        let mut daemons = daemons.map(|(_, daemon)| daemon);
        daemons.find(serves).map(|daemon| daemon.name)
    };
    let (whose, way) = match named.or_else(serving) {
        Some(name) => (
            format!("`{name}`"),
            format!("Add `--daemon {name}` to your commands to work in that Studio, or open"),
        ),
        None => ("of another home folder".to_owned(), "Open".to_owned()),
    };
    Some(format!(
        "Studio (pid {pid}) has the place open for the Renium daemon {whose}. {way} a copy of the place file"
    ))
}

/// Whether a Studio runs that no other daemon serves.
pub(crate) fn a_studio_may_connect() -> bool {
    let ports = LazyCell::new(crate::daemon::bridge_ports_of_other_daemons as fn() -> _);
    let mut open = crate::studio::diagnosis::studio_process_ids().into_iter();
    open.any(|pid| !is_served_on(pid, &ports))
}

fn is_new(pid: u32) -> bool {
    let started = crate::studio::diagnosis::studio_process_started_unix(pid);
    started.is_some_and(|started| seconds_since(started) < STARTING_STUDIO_SECONDS)
}

fn seconds_since(unix: u64) -> u64 {
    let now = std::time::UNIX_EPOCH.elapsed();
    now.map_or(0, |now| now.as_secs()).saturating_sub(unix)
}

/// How long after its start a Studio counts as opening the place its command
/// line names: the time before its plugin connects.
const STARTING_STUDIO_SECONDS: u64 = 120;

/// The place a Studio Edit window shows, or the one it is still starting on.
fn window_place((pid, line, started): &StudioWindow) -> Option<StudioReopenTarget> {
    if let Some(session) = headless::of(*pid) {
        return session.place();
    }
    if let Some(file) = crate::editor::review::local_place_path_for_pid(*pid) {
        return Some(StudioReopenTarget {
            file: Some(file),
            game_id: None,
            place_id: None,
        });
    }
    started
        .filter(|started| seconds_since(*started) < STARTING_STUDIO_SECONDS)
        .and_then(|_| launched_place(line))
}

/// The Studio windows on the place `target` names, and those that can never
/// serve its project: on another place, or the server or a player of a test. A
/// window that does not tell its place is neither; one whose title names no
/// place file is on another place than a file, and an engine without a window
/// tells its place until it closes. A window `clients` shows connected with
/// another published place has moved on from the one it started on. For the
/// project in `root` that names no place, a window is on another one where
/// `selector` cannot mean it, or it belongs to another project. One that
/// another daemon serves is only on a file, which no second window can open.
pub(crate) fn place_windows(
    target: Option<&StudioReopenTarget>,
    root: &Path,
    selector: &str,
    clients: &[Value],
    windows: &[StudioWindow],
) -> (Vec<u32>, Vec<u32>) {
    let canonical = |file: &Path| fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    let wanted = target.and_then(|target| target.file.as_deref().map(canonical));
    let of_a_file = target.map_or_else(
        || crate::studio::target::names_place_file(selector),
        |target| target.file.is_some(),
    );
    let moved_on = |target: &StudioReopenTarget, pid: u32| {
        target.file.is_none()
            && clients.iter().any(|client| {
                client["role"] == "edit"
                    && client["pid"] == pid
                    && (json!(target.game_id) != client["gameId"]
                        || json!(target.place_id) != client["placeId"])
            })
    };
    let ports = LazyCell::new(crate::daemon::bridge_ports_of_other_daemons as fn() -> _);
    let is_served_by_another =
        |pid: u32| !clients.iter().any(|client| client["pid"] == pid) && is_served_on(pid, &ports);
    let (mut on, mut elsewhere) = (Vec::new(), Vec::new());
    for window in windows {
        let pid = window.0;
        let is_test =
            crate::studio::automation::test_processes::test_role_from_command_line(&window.1)
                .is_some();
        let place = window_place(window).filter(|_| !is_test);
        let is_foreign = || {
            let file = place.as_ref().and_then(|place| place.file.as_deref());
            let client = clients.iter().find(|client| client["pid"] == pid);
            project_of(file, client.unwrap_or(&Value::Null))
                .is_some_and(|project| is_another_project(&project, root))
        };
        let is_on = match (&place, target) {
            (Some(place), Some(target)) => Some(
                place.file.as_deref().map(canonical) == wanted
                    && (place.game_id, place.place_id) == (target.game_id, target.place_id)
                    && !moved_on(target, pid),
            ),
            (_, None) if selector.trim().is_empty() && is_foreign() => Some(false),
            (Some(place), None) => {
                let selector = selector.trim();
                (!selector.is_empty() && !crate::studio::target::may_mean(selector, place))
                    .then_some(false)
            }
            (None, _) => {
                let shows_no_file = || {
                    crate::studio::input::studio_window_title(pid)
                        .is_ok_and(|title| !title.contains(".rbxl"))
                };
                let is_closing =
                    || headless::of(pid).is_some_and(|session| session.is_windowless());
                (is_test || is_closing() || of_a_file && shows_no_file()).then_some(false)
            }
        };
        match is_on {
            Some(true) if wanted.is_some() => on.push(pid),
            Some(false) => elsewhere.push(pid),
            _ if is_served_by_another(pid) => elsewhere.push(pid),
            Some(true) => on.push(pid),
            None => {}
        }
    }
    (on, elsewhere)
}

/// The folder of the project whose place a Studio has open: the one its file
/// lies in, else the one that named the place, as the list of Studios tells.
pub(crate) fn project_of(file: Option<&Path>, client: &Value) -> Option<PathBuf> {
    let file = file.map(|file| {
        crate::system::files::canonical_path(file).unwrap_or_else(|_| file.to_path_buf())
    });
    file.iter()
        .flat_map(|file| file.ancestors().skip(1))
        .find(|folder| folder.join(PROJECT_FILE_NAME).is_file())
        .map(Path::to_path_buf)
        .or_else(|| client["project"].as_str().map(PathBuf::from))
}

/// Whether `project` is neither the project in `root` nor the same one in
/// another worktree of its Git repository.
pub(crate) fn is_another_project(project: &Path, root: &Path) -> bool {
    let [project, root] = [project, root].map(|folder| fs::canonicalize(folder).ok());
    let part = |folder: &Option<PathBuf>| part_of_repository(folder.as_deref()?);
    project != root && part(&project).is_none_or(|own| Some(own) != part(&root))
}

/// The repository a folder lies in, whichever of its worktrees that is in, and
/// where in the worktree it lies.
fn part_of_repository(folder: &Path) -> Option<(PathBuf, PathBuf)> {
    let git = |folder: &&Path| folder.join(".git").exists();
    let worktree = folder.ancestors().find(git)?;
    let mut repository = worktree.join(".git");
    if repository.is_file() {
        let link = fs::read_to_string(&repository).ok()?;
        repository = worktree.join(link.strip_prefix("gitdir:")?.trim());
        let shared = fs::read_to_string(repository.join("commondir")).ok()?;
        repository.push(shared.trim());
    }
    let within = folder.strip_prefix(worktree).ok()?.to_path_buf();
    Some((fs::canonicalize(repository).ok()?, within))
}

/// The Studio Edit window still starting on this published place, so a second
/// open reuses it as a file open reuses a window by its file.
pub(crate) fn starting_published_studio(
    game_id: i64,
    place_id: i64,
    clients: &[Value],
) -> Option<Value> {
    let target = StudioReopenTarget {
        file: None,
        game_id: Some(game_id),
        place_id: Some(place_id),
    };
    let pid = window_on(&target, clients)?;
    Some(json!({
        "ok": true,
        "alreadyOpen": true,
        "pid": pid,
        "gameId": game_id,
        "placeId": place_id,
    }))
}

pub(crate) fn studio_windows() -> Vec<StudioWindow> {
    #[cfg(test)]
    if let Some(windows) = TEST_STUDIO_WINDOWS.get() {
        return windows();
    }
    crate::studio::automation::test_processes::studio_command_lines()
        .into_iter()
        .map(|(pid, line)| {
            let started = launched_place(&line)
                .and_then(|_| crate::studio::diagnosis::studio_process_started_unix(pid));
            (pid, line, started)
        })
        .collect()
}

/// The `windows` of tests of this place. Each names both the file and the ids.
pub(crate) fn tests_of(target: &StudioReopenTarget, windows: &[StudioWindow]) -> Vec<u32> {
    let canonical = |file: &Path| fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    let is_test = |line: &str| {
        crate::studio::automation::test_processes::test_role_from_command_line(line).is_some()
    };
    let windows = windows.iter().filter(|(_, line, _)| {
        let (file, ids) = named_places(line);
        is_test(line)
            && match target.file.as_deref() {
                Some(wanted) => file.is_some_and(|file| canonical(&file) == canonical(wanted)),
                None => ids.is_some() && ids == target.game_id.zip(target.place_id),
            }
    });
    windows.map(|(pid, ..)| *pid).collect()
}

/// The place a Studio command line opens: a place file, or the published
/// place of `--universeId` and `--placeId`.
fn launched_place(command_line: &str) -> Option<StudioReopenTarget> {
    let (file, ids) = named_places(command_line);
    let ids = ids.filter(|_| file.is_none());
    (file.is_some() || ids.is_some()).then_some(StudioReopenTarget {
        file,
        game_id: ids.map(|ids| ids.0),
        place_id: ids.map(|ids| ids.1),
    })
}

fn named_places(command_line: &str) -> (Option<PathBuf>, Option<(i64, i64)>) {
    let mut quoted = false;
    let mut tokens = command_line
        .split(|letter: char| {
            quoted ^= letter == '"';
            letter.is_whitespace() && !quoted
        })
        .map(|token| token.trim_matches('"'));
    let (mut file, mut game_id, mut place_id) = (None, None, None);
    while let Some(token) = tokens.next() {
        let slot = match token.trim_start_matches('-').to_ascii_lowercase().as_str() {
            "universeid" => &mut game_id,
            "placeid" => &mut place_id,
            name if name.ends_with(".rbxl") || name.ends_with(".rbxlx") => {
                file = Some(PathBuf::from(token)).filter(|path| path.is_absolute());
                continue;
            }
            _ => continue,
        };
        *slot = tokens.next().and_then(|id| id.parse::<i64>().ok());
    }
    (file, game_id.zip(place_id))
}

pub fn launch_exact_studio(target: &StudioReopenTarget, studio: Kind) -> Result<Value> {
    if let Some(file) = target.file.as_deref() {
        return launch_studio(Some(file), None, studio, false);
    }
    match (target.game_id, target.place_id) {
        (Some(game_id), Some(place_id)) => launch_published_studio(game_id, place_id, studio),
        _ => bail!("Studio reopen target has neither a local file nor published place IDs"),
    }
}

/// Two Studio windows that start within the same seconds both refresh the
/// shared Roblox session, one of them with the cookie the other just replaced;
/// that window is answered 401 and Studio signs every window out. Launches
/// wait for this gap after the previous one.
#[cfg(not(target_os = "linux"))]
const STUDIO_LAUNCH_GAP: Duration = Duration::from_secs(8);
#[cfg(not(target_os = "linux"))]
static LAST_STUDIO_LAUNCH: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);

/// The gap holds across every Renium process on the machine (several daemons
/// launch Studios independently): the last launch time is kept in a file
/// under the launch folder, guarded by a lock file.
#[cfg(not(target_os = "linux"))]
fn launch_turn() -> Result<LaunchTurn> {
    let mut last_launch = LAST_STUDIO_LAUNCH
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(previous) = *last_launch {
        let since = previous.elapsed();
        if since < STUDIO_LAUNCH_GAP {
            std::thread::sleep(STUDIO_LAUNCH_GAP - since);
        }
    }
    if let Ok(dir) = launch_dir()
        && fs::create_dir_all(&dir).is_ok()
    {
        let lock = dir.join("launch.lock");
        let stamp = dir.join("launch.at");
        let started = Instant::now();
        let held = loop {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock)
            {
                Ok(_) => break true,
                Err(_) => {
                    let stale = fs::metadata(&lock)
                        .and_then(|meta| meta.modified())
                        .ok()
                        .and_then(|modified| modified.elapsed().ok())
                        .is_some_and(|age| age > Duration::from_secs(60));
                    if stale {
                        let _ = fs::remove_file(&lock);
                    }
                    if started.elapsed() > Duration::from_secs(120) {
                        break false;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
        };
        let now_ms = || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |value| value.as_millis() as u64)
        };
        if held {
            let last = fs::read_to_string(&stamp)
                .ok()
                .and_then(|text| text.trim().parse::<u64>().ok())
                .unwrap_or(0);
            let since = Duration::from_millis(now_ms().saturating_sub(last));
            if since < STUDIO_LAUNCH_GAP {
                std::thread::sleep(STUDIO_LAUNCH_GAP - since);
            }
            let _ = fs::write(&stamp, now_ms().to_string());
            let _ = fs::remove_file(&lock);
        }
    }
    *last_launch = Some(Instant::now());
    Ok(LaunchTurn)
}

/// Nothing to hold here: the gap is over when the turn is given.
#[cfg(not(target_os = "linux"))]
struct LaunchTurn;

#[cfg(target_os = "linux")]
fn launch_turn() -> Result<Option<fs::File>> {
    sign_in_turn::take(&thread::sleep)
}

/// Refuses to start Studio from a test build. Every launch passes here before
/// it builds the project, sets recovery files aside or closes orphaned test
/// windows.
pub(crate) fn refuse_test_launch() -> Result<()> {
    if cfg!(test) {
        bail!("A test never launches Studio");
    }
    Ok(())
}

/// Starts Studio, after a test build is refused.
pub(crate) fn spawn_studio(executable: &Path, arguments: &[&OsStr]) -> Result<u32> {
    refuse_test_launch()?;
    #[cfg(target_os = "macos")]
    if let Some(reason) = crate::studio::diagnosis::blocked_launch() {
        bail!(reason);
    }
    let _turn = launch_turn()?;
    #[cfg(not(target_os = "linux"))]
    crate::studio::native::patches::set_studio_flags(executable);
    #[cfg(windows)]
    {
        let pid = windows_launch::spawn(executable, arguments)?;
        crate::studio::input::answer_start_of(pid);
        Ok(pid)
    }
    #[cfg(target_os = "macos")]
    {
        // Every Studio process counts, not only the ones that own a window:
        // the server and clients of an orphaned test may show no window at
        // one moment and one the next, and would pass for the new launch.
        let existing = crate::studio::diagnosis::studio_process_ids()
            .into_iter()
            .collect::<std::collections::HashSet<_>>();
        let bundle = executable
            .ancestors()
            .find(|path| path.extension() == Some(OsStr::new("app")))
            .with_context(|| {
                format!(
                    "Could not determine the Studio app bundle from {}",
                    executable.display()
                )
            })?;
        let status = Command::new("/usr/bin/open")
            .args(["-g", "-n", "-a"])
            .arg(bundle)
            // Qt otherwise explicitly activates new Play processes after
            // Launch Services has already opened the Edit app in background.
            .args(["--env", "RENIUM_BACKGROUND_LAUNCH=1"])
            .arg("--args")
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .with_context(|| format!("Failed to launch {} in the background", bundle.display()))?;
        if !status.success() {
            bail!("Could not launch {} in the background", bundle.display());
        }
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(5) {
            if let Some(pid) = crate::studio::diagnosis::studio_process_ids()
                .into_iter()
                .find(|pid| !existing.contains(pid))
            {
                crate::studio::input::answer_start_of(pid);
                return Ok(pid);
            }
            thread::sleep(Duration::from_millis(25));
        }
        bail!(
            "{} launched, but its process did not become visible",
            bundle.display()
        );
    }
    #[cfg(target_os = "linux")]
    {
        let pid = vinegar::spawn(executable, arguments)?;
        thread::spawn(move || {
            if let Err(error) = crate::studio::native::serializer::protect_started(pid) {
                crate::app::output::log_global(
                    1,
                    format_args!("[renium] Studio {pid} may open in front: {error:#}"),
                );
            }
        });
        crate::studio::input::answer_start_of(pid);
        Ok(pid)
    }
}

fn detect_init_source_root(root: &Path) -> Result<PathBuf> {
    if let Some(path) = config::renium_project_file(root)? {
        return Ok(config::load_project(Some(&path), None)?.project.source_root);
    }
    for candidate in ["src", "source", "Source", "game"] {
        if root.join(candidate).is_dir() {
            return Ok(PathBuf::from(candidate));
        }
    }
    Ok(PathBuf::from("src"))
}

fn init_files(
    root: &Path,
    source_root: &Path,
    args: &InitArgs,
    rojo_project: Option<&Path>,
) -> Result<Vec<(PathBuf, Vec<u8>)>> {
    let renium_instructions = agent_instructions()?;
    let agent_instructions = merged_instruction_file(&root.join("AGENTS.md"))?;
    let claude_instructions = merged_instruction_file(&root.join("CLAUDE.md"))?;
    let name = root
        .file_name()
        .and_then(OsStr::to_str)
        .filter(|name| !name.is_empty())
        .unwrap_or("Renium project");
    let project = new_project_file(source_root, rojo_project, args.guides)?;
    let mut files = vec![
        (root.join("AGENTS.md"), agent_instructions),
        (root.join(PROJECT_INSTRUCTIONS_FILE), renium_instructions),
        (root.join("CLAUDE.md"), claude_instructions),
        (root.join(PROJECT_FILE_NAME), project),
        (
            root.join(".renium/.gitignore"),
            crate::project::package_links::RENIUM_DIR_GITIGNORE
                .as_bytes()
                .to_vec(),
        ),
    ];
    files.extend(
        agent_guides()?
            .into_iter()
            .map(|(name, content)| (root.join(PROJECT_GUIDES_DIRECTORY).join(name), content)),
    );
    let features = args.with.iter().copied().collect::<BTreeSet<_>>();
    if features.contains(&InitFeature::Git) {
        let mut ignored = "build/\nnode_modules/\n".to_string();
        if features.contains(&InitFeature::RobloxTs) {
            ignored.push_str("/out/\n/include/\n");
        }
        if features.contains(&InitFeature::Wally) {
            ignored.push_str("/Packages/\n/ServerPackages/\n/DevPackages/\n");
        }
        files.push((root.join(".gitignore"), ignored.into()));
    }
    if features.contains(&InitFeature::Wally) {
        files.push((
            root.join("wally.toml"),
            format!(
                "[package]\nname = \"local/{}\"\nversion = \"0.1.0\"\nregistry = \"https://github.com/UpliftGames/wally-index\"\nrealm = \"shared\"\n\n[place]\nshared-packages = \"game.ReplicatedStorage.Packages\"\nserver-packages = \"game.ServerStorage.ServerPackages\"\n\n[dependencies]\n",
                safe_file_stem(name)
            )
            .into_bytes(),
        ));
    }
    if features.contains(&InitFeature::Selene) {
        files.push((
            root.join("selene.toml"),
            b"std = \"roblox\"\nexclude = [\"Packages/**\"]\n".to_vec(),
        ));
    }
    if features.contains(&InitFeature::Docs) {
        files.push((
            root.join("README.md"),
            format!("# {name}\n\nRun `rbx build` to create a Roblox place from this project.\n")
                .into_bytes(),
        ));
    }
    if features.contains(&InitFeature::RobloxTs) {
        let tsconfig = json!({ "compilerOptions": {
            "allowSyntheticDefaultImports": true,
            "downlevelIteration": true,
            "jsx": "react",
            "jsxFactory": "React.createElement",
            "jsxFragmentFactory": "React.Fragment",
            "module": "commonjs",
            "moduleResolution": "Node",
            "noLib": true,
            "resolveJsonModule": true,
            "experimentalDecorators": true,
            "forceConsistentCasingInFileNames": true,
            "moduleDetection": "force",
            "strict": true,
            "target": "ESNext",
            "typeRoots": ["node_modules/@rbxts"],
            "rootDir": "src",
            "outDir": "out",
            "baseUrl": "src",
            "incremental": true,
            "tsBuildInfoFile": "out/tsconfig.tsbuildinfo"
        } });
        files.push((
            root.join("package.json"),
            format!(
                "{{\n  \"name\": \"{}\",\n  \"private\": true,\n  \"scripts\": {{\n    \"build\": \"rbxtsc\",\n    \"watch\": \"rbxtsc -w\"\n  }},\n  \"devDependencies\": {{\n    \"@rbxts/compiler-types\": \"3.0.0-types.0\",\n    \"@rbxts/types\": \"1.0.940\",\n    \"roblox-ts\": \"3.0.0\"\n  }}\n}}\n",
                safe_file_stem(name)
            )
            .into_bytes(),
        ));
        files.push((
            root.join("tsconfig.json"),
            (serde_json::to_string_pretty(&tsconfig)? + "\n").into_bytes(),
        ));
        if let Some(project) = rojo_project.filter(|project| !project.exists()) {
            files.extend(roblox_ts_files(root, project.to_path_buf())?);
        }
    }
    Ok(files)
}

/// Tells what the new project maps, and what is wrong with it.
fn look_at_new_project(root: &Path, plan: &mut InitPlan) -> Result<()> {
    let maps = plan.rojo_project.is_none() && plan.create.iter().any(|p| p == PROJECT_FILE_NAME);
    let loaded = config::load_project(Some(root), None).and_then(|mut loaded| {
        if maps {
            plan.mapped = config::map_sources(&mut loaded)?;
        }
        config::stage_to_read(&loaded, None).map(|stage| (loaded, stage))
    });
    plan.warning = match loaded {
        Ok((loaded, stage)) => match config::unbuilt_sources_note(&loaded, &stage)? {
            None => files_to_import(&loaded)?,
            note => note,
        },
        Err(error) => Some(format!("The project does not build yet: {error:#}")),
    };
    Ok(())
}

/// The Rojo project a new Renium project goes by: the one named, or else what
/// is in the folder.
fn rojo_project_to_go_by(root: &Path, named: Option<&Path>) -> Result<Option<PathBuf>> {
    match (config::renium_project_file(root)?, named) {
        (Some(project), Some(file)) => bail!(
            "{} is there already; \"rojoProject\": \"{}\" in it, in place of its tree, has it go by that file",
            project.display(),
            file.file_name().unwrap_or_default().to_string_lossy()
        ),
        (Some(_), None) => Ok(None),
        (None, Some(file)) => config::rojo_project_named(root, file).map(Some),
        (None, None) => config::rojo_project_in(root),
    }
}

/// roblox-ts compiles for the Rojo project beside it, and not without one.
/// The file of the one that a folder without a project gets for it.
fn new_roblox_ts_project(
    args: &InitArgs,
    root: &Path,
    rojo_project: Option<&Path>,
) -> Result<Option<PathBuf>> {
    let starts = args.with.contains(&InitFeature::RobloxTs)
        && rojo_project.is_none()
        && config::renium_project_file(root)?.is_none();
    Ok(starts.then(|| root.join("default.project.json")))
}

/// The place Studio's Baseplate template makes, in the stores of a new project.
fn store_baseplate(root: &Path, source_root: &Path) -> Result<()> {
    // A store that is missing would be pulled from the place open in Studio.
    let resolve = |service: &str| {
        let (store, service) = crate::bytecode::resolve_bytecode_settings_file(
            None,
            Some(service),
            None,
            root,
            source_root,
        )?;
        if !store.exists() {
            crate::bytecode::make_store(&store, &service)?;
        }
        Ok((store, service))
    };
    crate::automation::reconcile::history::as_one_edit(root, || {
        // The stores stand first: what is missing in them would be pulled from
        // the Studio that happens to be open, which shows another place.
        for service in [
            "Workspace",
            "Lighting",
            "SoundService",
            "StarterPlayer",
            "TextChatService",
        ] {
            crate::bytecode::make_store(&resolve(service)?.0, service)?;
        }
        let ops = parse_batch_ops(include_str!("new_place.json"))?;
        let mapped = crate::bytecode::target::MappedStores::default();
        apply_store_batch(
            ops,
            &resolve,
            crate::bytecode::ScriptFiles::TakenIn,
            &mapped,
            false,
            false,
        )
    })?;
    Ok(())
}

/// Where it fails, the check of the new project names the way on.
fn compile_first(root: &Path) {
    let compiled =
        config::load_project(Some(root), None).and_then(|loaded| compile_roblox_ts(&loaded));
    if let Err(error) = compiled {
        crate::log_global(2, format_args!("{error:#}"));
    }
}

/// The project of a new roblox-ts game, and a first script on each side where
/// there is no source yet.
fn roblox_ts_files(root: &Path, project: PathBuf) -> Result<Vec<(PathBuf, Vec<u8>)>> {
    let name = root.file_name().unwrap_or_default().to_string_lossy();
    let tree = json!({
        "name": name,
        "globIgnorePaths": ["**/package.json", "**/tsconfig.json"],
        "tree": {
            "$className": "DataModel",
            "ReplicatedStorage": {
                "rbxts_include": {
                    "$path": "include",
                    "node_modules": {
                        "$className": "Folder",
                        "@rbxts": { "$path": "node_modules/@rbxts" }
                    }
                },
                "TS": { "$path": "out/shared" }
            },
            "ServerScriptService": { "TS": { "$path": "out/server" } },
            "StarterPlayer": { "StarterPlayerScripts": { "TS": { "$path": "out/client" } } }
        }
    });
    let mut files = vec![(
        project,
        (serde_json::to_string_pretty(&tree)? + "\n").into_bytes(),
    )];
    if !root.join("src").exists() {
        let hello = |side: &str| {
            format!(
                "import {{ makeHello }} from \"shared/module\";\n\nprint(makeHello(\"main.{side}.ts\"));\n"
            )
        };
        let module =
            "export function makeHello(name: string) {\n\treturn `Hello from ${name}!`;\n}\n";
        files.extend([
            (root.join("src/shared/module.ts"), module.into()),
            (
                root.join("src/server/main.server.ts"),
                hello("server").into(),
            ),
            (
                root.join("src/client/main.client.ts"),
                hello("client").into(),
            ),
        ]);
    }
    Ok(files)
}

/// A project file of what differs from the usual, and with `rojo_project` one
/// that goes by that file.
fn new_project_file(
    source_root: &Path,
    rojo_project: Option<&Path>,
    guides: Guides,
) -> Result<Vec<u8>> {
    let mut project = Map::new();
    project.insert("schemaVersion".to_string(), json!(1));
    if let Some(name) = rojo_project.and_then(Path::file_name) {
        project.insert("rojoProject".to_string(), json!(name.to_string_lossy()));
    } else if source_root != Path::new("src") {
        project.insert("sourceRoot".to_string(), json!(path_text(source_root)));
    }
    if guides == Guides::Never {
        let settings = json!({ "agentGuides": "never" });
        project.insert("settings".to_string(), settings);
    }
    Ok((serde_json::to_string_pretty(&project)? + "\n").into_bytes())
}

pub(crate) fn ensure_project_file(root: &Path, source_root: &Path) -> Result<PathBuf> {
    if let Some(path) = config::own_project_file(root)? {
        return Ok(path);
    }
    let path = root.join(PROJECT_FILE_NAME);
    fs::create_dir_all(root).with_context(|| format!("Failed to create {}", root.display()))?;
    let project = new_project_file(source_root, None, Guides::Auto)?;
    atomic_write_file(&path, &project)?;
    crate::system::listing::list_again();
    Ok(path)
}

/// Makes a project of a place's folder. Returns what of the sources that are
/// there already its project file maps where, once it is new or came from a
/// project that was `empty`.
pub(crate) fn initialize_place_root(
    root: &Path,
    source_root: &Path,
    empty: bool,
) -> Result<BTreeMap<String, String>> {
    fs::create_dir_all(root.join(source_root))
        .with_context(|| format!("Failed to create {}", root.join(source_root).display()))?;
    if !empty && config::own_project_file(root)?.is_some() {
        return Ok(BTreeMap::new());
    }
    let path = ensure_project_file(root, source_root)?;
    config::map_sources(&mut config::load_project(Some(&path), None)?)
}

pub(crate) fn refresh_agent_instructions(root: &Path) -> Result<()> {
    // A copy for a turn has those of its project.
    if super::copies::project_of(root).is_some() {
        return Ok(());
    }
    let instructing = crate::app::profile::span("agent instructions written");
    for name in ["AGENTS.md", "CLAUDE.md"] {
        let path = root.join(name);
        write_bytes_if_changed(&path, &merged_instruction_file(&path)?)?;
    }
    drop(instructing);
    let guiding = crate::app::profile::span("agent guides written");
    let destination = root.join(PROJECT_GUIDES_DIRECTORY);
    fs::create_dir_all(&destination)
        .with_context(|| format!("Failed to create {}", destination.display()))?;
    let guides = agent_guides()?;
    let practices = destination.join(BEST_PRACTICES_DIRECTORY);
    fs::create_dir_all(&practices)
        .with_context(|| format!("Failed to create {}", practices.display()))?;
    let expected = guides
        .iter()
        .map(|(name, _)| destination.join(name))
        .chain([destination.join(PROJECT_MAP_FILE)])
        .collect::<BTreeSet<_>>();
    for directory in [&destination, &practices] {
        for entry in fs::read_dir(directory)? {
            let path = entry?.path();
            if path.is_file()
                && path.extension().and_then(OsStr::to_str) == Some("md")
                && !expected.contains(&path)
            {
                unless_gone(fs::remove_file(path))?;
            }
        }
    }
    for (name, content) in guides {
        write_bytes_if_changed(&destination.join(name), &content)?;
    }
    write_bytes_if_changed(
        &root.join(PROJECT_INSTRUCTIONS_FILE),
        &agent_instructions()?,
    )?;
    drop(guiding);
    refresh_project_map(root)?;
    Ok(())
}

const BEST_PRACTICES_DIRECTORY: &str = "best-practices";
const PROJECT_MAP_FILE: &str = "map.md";
const PROJECT_MAP_CACHE_FILE: &str = "map-cache.json";
const PROJECT_MAP_MAX_CHARS: usize = 10_000;
const PROJECT_MAP_INSTANCE_CHARS: usize = 4_000;

/// Writes `RENIUM/map.md`: every script file in the tree of the folders, each
/// service's other instances two levels deep with sibling runs folded (Wall1-8
/// Part), and the common services that are empty or have no store yet. Agents read it instead of spending
/// their first call on `rbx tr`. The map of a multi-place project sits at its
/// root and has a section per place.
///
/// The scripts are those of the files, so one that no store has yet is there
/// too (`mapped_scripts`). Each store's line is kept in
/// `.renium/map-cache.json` beside the size and modification time of the store
/// it came from, so only a store that changed is decoded again. A line read
/// from a store modified in the moments before the read counts the next time
/// only with the same contents: a coarse file clock can give a second write of
/// the same size the same stamp.
/// How coarse, its stamps tell: those in whole seconds are a FAT drive's.
pub(crate) fn refresh_project_map(root: &Path) -> Result<()> {
    let reading = crate::app::profile::span("project map cache read");
    let (root, places) = match load_experience(root)? {
        Some(layout) => (
            layout.root,
            layout
                .places
                .into_iter()
                .map(|place| (Some(place.alias), place.root))
                .collect(),
        ),
        None => (root.to_path_buf(), vec![(None, root.to_path_buf())]),
    };
    let script_chars = PROJECT_MAP_MAX_CHARS / places.len().max(1);
    let cache_path = root.join(".renium").join(PROJECT_MAP_CACHE_FILE);
    let cached = fs::read(&cache_path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    drop(reading);
    let (mut stores, mut mapped) = (Map::new(), Map::new());
    let mut sections = Vec::new();
    for (alias, place) in places {
        let key = relative(&root, &place);
        let before = cached.as_ref().map(|cached| &cached["scripts"][&key]);
        let (scripts, read) = std::thread::scope(|scope| {
            let scripts = scope.spawn(|| mapped_scripts(&place, script_chars, before));
            let read = project_map_stores((&root, &place), cached.as_ref(), &mut stores);
            (scripts.join(), read)
        });
        let (scripts, now) = scripts.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        mapped.insert(key, now);
        let (lines, ground) = read?;
        sections.push(MapSection {
            place: alias.map(|alias| format!("{alias} ({})", relative(&root, &place))),
            facts: place_facts::known_place(&place)
                .into_iter()
                .chain(ground)
                .collect::<Vec<_>>()
                .join("; "),
            start_condition: crate::studio::automation::start_condition(&place),
            scripts,
            lines,
        });
    }
    let _written = crate::app::profile::span("project map written");
    let guides = root.join(PROJECT_GUIDES_DIRECTORY);
    fs::create_dir_all(&guides)?;
    crate::project::version_control::ensure_project_map_ignored(&guides, PROJECT_MAP_FILE)?;
    write_bytes_if_changed(
        &guides.join(PROJECT_MAP_FILE),
        project_map_markdown(&crate::app::mcp::checks::listing(&root), &sections).as_bytes(),
    )?;
    let cache = json!({ "stores": stores, "scripts": mapped });
    if !cache_path.with_file_name(".gitignore").exists() {
        crate::project::version_control::ensure_renium_local_state_ignored(&root)?;
    }
    if cached.as_ref() != Some(&cache) {
        write_bytes_if_changed(&cache_path, &serde_json::to_vec(&cache)?)?;
    }
    Ok(())
}

/// The line of each store of the project at `place` that has one, and where
/// its ground is. A line comes from the map `cached` before while its store
/// stands as it did; `stores` gains what the next map is to know of each.
fn project_map_stores(
    (root, place): (&Path, &Path),
    cached: Option<&Value>,
    stores: &mut Map<String, Value>,
) -> Result<(MapLines, Option<String>)> {
    let clock_grain = |modified: u128| match modified % 1_000_000_000 {
        0 => 2_500_000_000,
        _ => 50_000_000,
    };
    let nanos = |time: std::time::SystemTime| {
        time.duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos())
    };
    let (mut lines, mut ground) = (Vec::new(), None);
    let listing = crate::app::profile::span("project map stores listed");
    let files = crate::project::storage::store_files(place)?;
    drop(listing);
    for store in files {
        let Ok(metadata) = fs::metadata(&store) else {
            continue;
        };
        let label = store
            .strip_prefix(place.join("instances"))
            .unwrap_or(&store)
            .with_extension("")
            .iter()
            .map(|part| part.to_string_lossy())
            .collect::<Vec<_>>()
            .join(".");
        let key = store
            .strip_prefix(root)
            .unwrap_or(&store)
            .to_string_lossy()
            .replace('\\', "/");
        let modified = metadata.modified().map_or(0, nanos);
        let stamp = format!("{}:{modified}", metadata.len());
        let read = nanos(std::time::SystemTime::now());
        let settled = read.saturating_sub(modified) > clock_grain(modified);
        let before = cached.and_then(|cache| cache.get("stores")?.get(&key));
        let kept = before.filter(|entry| {
            entry["stamp"] == stamp.as_str()
                && entry.get("line").is_some()
                && (entry["settled"] == true
                    || OutlinedFile::read(&store, |file| Ok(file.digest()))
                        .is_ok_and(|digest| entry["digest"] == digest))
        });
        let mut entry = match kept {
            Some(entry) => entry.clone(),
            None => project_map_store_line(&store, &label, before)?,
        };
        entry["stamp"] = json!(stamp);
        entry["settled"] = json!(settled);
        let text = |key: &str| entry[key].as_str().map(str::to_owned);
        ground = ground.or(text("ground"));
        if let Some(line) = text("line") {
            lines.push((label, line));
        }
        stores.insert(key, entry);
    }
    Ok((lines, ground))
}

static MAPPED_MEANWHILE: Mutex<Option<std::thread::JoinHandle<Result<()>>>> = Mutex::new(None);

/// Maps what a command wrote while Studio takes it, so that little is left to
/// `refresh_project_maps` at its end.
pub(crate) fn map_meanwhile() {
    let mut mapped = MAPPED_MEANWHILE.lock_recover();
    if mapped.is_none() {
        *mapped = Some(std::thread::spawn(|| refresh_maps_of(loaded_homes())));
    }
}

/// Refreshes the map of every project this command loaded and of the project
/// `project` or the current directory belongs to, where the project keeps its
/// guide copies.
pub(crate) fn refresh_project_maps(project: Option<&Path>) -> Result<()> {
    finish_mapping();
    refresh_maps_of(homes_to_map(project))
}

/// `refresh_project_maps` beside the command that comes next.
pub(crate) fn refresh_project_maps_beside(project: Option<&Path>) {
    let homes = homes_to_map(project);
    let mut mapped = MAPPED_MEANWHILE.lock_recover();
    let earlier = mapped.take();
    *mapped = Some(std::thread::spawn(|| {
        _ = earlier.map(std::thread::JoinHandle::join);
        refresh_maps_of(homes)
    }));
}

/// Windows moves no folder that a map is being made of.
pub(crate) fn finish_mapping() {
    if let Some(mapped) = MAPPED_MEANWHILE.lock_recover().take() {
        _ = mapped.join();
    }
}

fn homes_to_map(project: Option<&Path>) -> BTreeSet<PathBuf> {
    let _span = crate::app::profile::span("project map homes");
    let mut homes = loaded_homes();
    homes.extend(agent_files_root(project).ok().flatten());
    homes
}

fn loaded_homes() -> BTreeSet<PathBuf> {
    let roots = crate::project::storage::project_roots().into_iter();
    roots
        .map(|root| find_experience_root(&root).ok().flatten().unwrap_or(root))
        .collect()
}

fn refresh_maps_of(homes: BTreeSet<PathBuf>) -> Result<()> {
    let mut outcome = Ok(());
    for home in homes {
        if home.join(PROJECT_GUIDES_DIRECTORY).is_dir() {
            outcome = outcome.and(refresh_project_map(&home));
        }
    }
    outcome
}

pub(crate) fn project_scripts(place: &Path) -> BTreeSet<String> {
    scripts_and_folders(place, &script_sources(place)).0
}

fn script_sources(place: &Path) -> Vec<PathBuf> {
    use crate::project::storage::source_folders;
    let folders = source_folders(place);
    if folders.is_empty() {
        let _ = config::try_load_project(Some(place), None);
        return source_folders(place);
    }
    folders
}

fn scripts_and_folders(place: &Path, sources: &[PathBuf]) -> (BTreeSet<String>, Vec<String>) {
    let _span = crate::app::profile::span("project map scripts listed");
    let place = absolute_path(place);
    let trees = sources.par_iter().map(|source| source_tree(source));
    let (scripts, folders): (Vec<_>, Vec<_>) = trees.unzip();
    let [scripts, folders] = [scripts, folders].map(|paths| -> Vec<_> {
        let paths = paths.into_par_iter().flatten();
        paths.map(|path| relative(&place, &path)).collect()
    });
    (scripts.into_iter().collect(), folders)
}

/// The script lines of the map, as they were `before` while no folder has
/// changed since, and what the next map is to know of them. A folder's time
/// tells that a file came, went or got another name in it, but not on a FAT or
/// exFAT drive, whose times are whole hundredths of a second, and not of a
/// second change within one tick of the clock.
fn mapped_scripts(place: &Path, room: usize, before: Option<&Value>) -> (Vec<String>, Value) {
    let nanos = |time: std::time::SystemTime| {
        let since = time.duration_since(std::time::UNIX_EPOCH);
        since.map_or(0, |since| since.as_nanos() as u64)
    };
    let changed = |folder: &str| {
        let folder = fs::metadata(place.join(folder));
        folder.and_then(|folder| folder.modified()).map_or(0, nanos)
    };
    let sources = script_sources(place);
    let from = json!([crate::app::build::VERSION, room, sources]);
    if let Some(before) = before.filter(|before| before["from"] == from)
        && let Some(folders) = before["folders"].as_object()
        && (folders.iter().collect::<Vec<_>>().into_par_iter())
            .all(|(folder, at)| *at == changed(folder))
    {
        let lines = before["lines"].as_array().into_iter().flatten();
        let lines = lines.filter_map(|line| line.as_str().map(str::to_owned));
        return (lines.collect(), before.clone());
    }
    let began = nanos(std::time::SystemTime::now());
    let (scripts, mut folders) = scripts_and_folders(place, &sources);
    folders.extend(sources.iter().map(|source| relative(place, source)));
    let lines = project_map_script_lines(&scripts, room);
    let times = folders.into_par_iter().map(|folder| {
        let at = changed(&folder);
        let tells = at % 10_000_000 != 0 && began.saturating_sub(at) > 50_000_000;
        tells.then(|| (folder, json!(at)))
    });
    let folders = times.collect::<Option<Vec<_>>>().map(Map::from_iter);
    let now = json!({ "from": from, "folders": folders, "lines": lines });
    (lines, now)
}

fn project_map_script_lines(scripts: &BTreeSet<String>, mut room: usize) -> Vec<String> {
    let mut folders = BTreeMap::<&str, Vec<&str>>::new();
    for script in scripts {
        let (folder, file) = script.rsplit_once('/').unwrap_or((".", script.as_str()));
        folders.entry(folder).or_default().push(file);
    }
    let mut copies = BTreeMap::<String, usize>::new();
    let mut listed = Vec::new();
    for (folder, files) in &folders {
        let first = first_sibling_folder(folder);
        if first != *folder && folders.get(first.as_str()) == Some(files) {
            *copies.entry(first).or_insert(1) += 1;
        } else {
            listed.push((*folder, files));
        }
    }
    listed.sort_by_key(|(folder, _)| (folder.contains("/_Index/"), folder.matches('/').count()));
    let mut lines = BTreeMap::<Vec<&str>, (String, usize)>::new();
    let mut reached = BTreeSet::new();
    for (folder, files) in listed {
        let path = folder.split('/').collect::<Vec<_>>();
        let count = copies.get(folder).copied().unwrap_or(1);
        let mut line = match count {
            1 => String::new(),
            _ => format!(" x{count}"),
        };
        let mut named = 0;
        let ends = folder.match_indices('/').map(|(end, _)| end);
        let mut began = 0;
        for end in ends.chain([folder.len()]) {
            if reached.insert(&folder[..end]) {
                room = room.saturating_sub(end - began + 1);
            }
            began = end;
        }
        for file in files {
            let file = file.strip_suffix(".luau").unwrap_or(file);
            let separator = if named == 0 { ": " } else { ", " };
            if line.len() + separator.len() + file.len() > room {
                break;
            }
            line.extend([separator, file]);
            named += 1;
        }
        let left_out = files.len() - named;
        room = if left_out > 0 { 0 } else { room - line.len() };
        if named > 0 {
            lines.insert(path, (line, left_out));
        } else {
            let above = (1..path.len()).rev().map(|end| &path[..end]);
            let above = above
                .clone()
                .find(|above| lines.contains_key(*above))
                .unwrap_or(&path[..path.len().min(2)]);
            lines.entry(above.to_vec()).or_default().1 += left_out * count;
        }
    }
    // Where folders part that have no scripts of their own.
    let paths = lines.keys().cloned().collect::<Vec<_>>();
    for pair in paths.windows(2) {
        let both = pair[0].iter().zip(&pair[1]);
        let shared = both.take_while(|(one, other)| one == other).count();
        if shared > 0 {
            lines.entry(pair[0][..shared].to_vec()).or_default();
        }
    }
    let mut open = Vec::<&[&str]>::new();
    let tree = lines.iter().map(|(path, (files, left_out))| {
        while open.last().is_some_and(|above| !path.starts_with(above)) {
            open.pop();
        }
        let above = open.last().map_or(0, |above| above.len());
        let mut line = format!(
            "{}{}{files}",
            " ".repeat(open.len()),
            path[above..].join("/")
        );
        if *left_out > 0 {
            let separator = if files.contains(": ") { "," } else { ":" };
            line.push_str(&format!("{separator} +{left_out}"));
        }
        open.push(path);
        line
    });
    tree.collect()
}

fn first_sibling_folder(folder: &str) -> String {
    folder
        .split('/')
        .map(|part| match part.rsplit_once('_') {
            Some((name, number))
                if !name.is_empty()
                    && !number.is_empty()
                    && number.bytes().all(|byte| byte.is_ascii_digit()) =>
            {
                name
            }
            _ => part,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// What the map keeps of a store: its line, its ground and what they were made
/// from. An edit of values leaves the line of `before` as it is.
fn project_map_store_line(store: &Path, service: &str, before: Option<&Value>) -> Result<Value> {
    let _span = crate::app::profile::span("project map store line");
    let version = crate::app::build::VERSION;
    let before = before.filter(|before| before["version"] == version);
    OutlinedFile::read(store, |file| {
        let structure = file.structure();
        let stands =
            |before: &&Value| structure.is_some() && json!(structure) == before["structure"];
        let before = before.filter(stands);
        let marks = before.and_then(|before| Marks::deserialize(&before["marks"]).ok());
        let (line, marks) = match before.zip(marks) {
            Some((before, marks)) => (before["line"].clone(), marks),
            None => instances_line(&file.outline()?, service),
        };
        let values = file.values(&marks.rows(), |name| ["Size", "CFrame"].contains(&name))?;
        Ok(json!({
            "line": line, "ground": marks.ground(&values), "marks": marks, "version": version,
            "structure": structure, "digest": file.digest(),
        }))
    })
}

/// The line of a store with these instances, null where it has no root, and
/// what its ground is measured at.
fn instances_line(outline: &Outline, service: &str) -> (Value, Marks) {
    let Some(root) = outline.root(service) else {
        return Default::default();
    };
    let marks = match service {
        "Workspace" => Marks::of(outline, root),
        _ => Marks::default(),
    };
    let map = InstanceMap {
        outline,
        children: outline.children(root, MAP_LEVELS),
    };
    let mut line = match outline.len().saturating_sub(1) {
        0 => String::new(),
        count => format!("{service} ({count}): {}", map.below(root, 0)),
    };
    if let Some((cut, _)) = line.char_indices().nth(PROJECT_MAP_INSTANCE_CHARS) {
        line.truncate(cut);
    }
    (json!(line), marks)
}

const MAP_LEVELS: usize = 2;

/// The instances of a store as its line of the map lists them.
struct InstanceMap<'a> {
    outline: &'a Outline,
    children: ahash::AHashMap<usize, Vec<usize>>,
}

impl InstanceMap<'_> {
    fn of(&self, row: usize) -> &[usize] {
        self.children.get(&row).map_or(&[], Vec::as_slice)
    }

    fn is_script(&self, row: usize) -> bool {
        is_lua_source_class(self.outline.class(row))
    }

    /// Whether `next` goes on a run of numbered names, `Wall1 Part, Wall2
    /// Part`: they have one class and hold nothing.
    fn follows(&self, next: usize, row: usize) -> bool {
        let holds_nothing = |row: usize| self.of(row).is_empty();
        let (name, before) = (self.outline.name(next), self.outline.name(row));
        self.outline.class(next) == self.outline.class(row)
            && holds_nothing(next)
            && holds_nothing(row)
            && !name.contains('{')
            && follows_in_run(name, before)
    }

    /// The instances below `row`, those of a run as one (`Wall1-3 Part`), up
    /// to where the line is cut.
    fn below(&self, row: usize, depth: usize) -> String {
        const CUT: usize = PROJECT_MAP_INSTANCE_CHARS * 4;
        let kids = self.of(row);
        let listed = |kid: &&usize| {
            depth < MAP_LEVELS
                && !(self.is_script(**kid) && self.of(**kid).iter().all(|row| self.is_script(*row)))
        };
        let listed = kids.iter().filter(listed).copied().collect::<Vec<_>>();
        let mut text = String::new();
        for run in listed.chunk_by(|row, next| self.follows(*next, *row)) {
            let (one_by_one, whole) = match run {
                [first, _, .., last] => (&[][..], Some((*first, *last))),
                _ => (run, None),
            };
            for kid in one_by_one {
                let separator = if text.is_empty() { "" } else { ", " };
                let (name, class) = (self.outline.name(*kid), self.outline.class(*kid));
                text.extend([separator, name, " ", class]);
                let inside = self.below(*kid, depth + 1);
                if !inside.is_empty() {
                    text.extend(["{", &inside, "}"]);
                }
            }
            if let Some((first, last)) = whole {
                let separator = if text.is_empty() { "" } else { ", " };
                let name = run_name(self.outline.name(first), self.outline.name(last));
                text.extend([separator, &name, " ", self.outline.class(first)]);
            }
            if text.len() > CUT {
                return text;
            }
        }
        let left_out = kids.len() - listed.len();
        if left_out > 0 {
            let separator = if text.is_empty() { "" } else { ", " };
            text.push_str(&format!("{separator}+{left_out}"));
        }
        text
    }
}

/// One place's part of the map: its alias and folder in an experience, what
/// place it is, the condition its starts wait for, its script lines, and the
/// lines of its stores.
struct MapSection {
    place: Option<String>,
    facts: String,
    start_condition: Option<String>,
    scripts: Vec<String>,
    lines: MapLines,
}

/// Each store's label with its line, which is empty for an empty service.
type MapLines = Vec<(String, String)>;

const COMMON_SERVICES: [&str; 11] = [
    "Workspace",
    "ReplicatedStorage",
    "ServerScriptService",
    "ServerStorage",
    "StarterGui",
    "StarterPlayer",
    "StarterPack",
    "Lighting",
    "SoundService",
    "Teams",
    "ReplicatedFirst",
];

fn project_map_markdown(checks: &[String], sections: &[MapSection]) -> String {
    let mut out = String::from(
        "# Project map\n\nRefreshed by rbx after its commands: the scripts in their folders, `.luau` left out, then the other instances of each service (how many) two levels deep. `x3` is that many same-named folders, `Wall1-8` a run of names, `+3` what is left out. `rbx tr SERVICE PATH --depth N` shows more.\n\n",
    );
    if !checks.is_empty() {
        out.push_str(&format!(
            "Kept checks, which run again and tell only what changed:\n\n- {}\n\n",
            checks.join("\n- ")
        ));
    }
    let scripts = sections
        .iter()
        .flat_map(|section| &section.scripts)
        .map(String::len)
        .sum::<usize>();
    let widest = widest_map_line(
        sections
            .iter()
            .flat_map(|section| &section.lines)
            .map(|(_, line)| line.chars().count())
            .collect(),
        PROJECT_MAP_INSTANCE_CHARS.min(PROJECT_MAP_MAX_CHARS.saturating_sub(scripts)),
    );
    for MapSection {
        place,
        facts,
        start_condition,
        scripts,
        lines,
    } in sections
    {
        if let Some(place) = place {
            out.push_str(&format!("## {place}\n\n"));
        }
        if !facts.is_empty() {
            out.push_str(&format!("Place: {facts}\n"));
        }
        if let Some(condition) = start_condition {
            out.push_str(&format!(
                "Start condition ({}): every start and test waits for `{}`\n",
                crate::studio::automation::START_CONDITION_FILE,
                crate::studio::automation::one_line(condition)
            ));
        }
        for line in scripts {
            out.push_str(line);
            out.push('\n');
        }
        for (_, line) in lines.iter().filter(|(_, line)| !line.is_empty()) {
            match line.char_indices().nth(widest) {
                Some((cut, _)) => {
                    let line = &line[..cut];
                    out.push_str(line.rsplit_once(", ").map_or(line, |(kept, _)| kept));
                    out.push_str(", ...");
                }
                None => out.push_str(line),
            }
            out.push('\n');
        }
        let empty = |service: &str| {
            let line = lines.iter().find(|(label, _)| label == service);
            line.map(|(_, line)| line.is_empty())
        };
        for (what, state) in [
            ("Empty", Some(true)),
            (
                "No store yet (pulled from Studio on the first command that needs it)",
                None,
            ),
        ] {
            let services = COMMON_SERVICES.into_iter();
            let services = services.filter(|service| empty(service) == state);
            let services = services.collect::<Vec<_>>().join(", ");
            if !services.is_empty() {
                out.push_str(&format!("{what}: {services}\n"));
            }
        }
        if place.is_some() {
            out.push('\n');
        }
    }
    out
}

fn widest_map_line(mut lengths: Vec<usize>, mut room: usize) -> usize {
    const SHORTEST: usize = 60;
    lengths.sort_unstable();
    for (index, length) in lengths.iter().enumerate() {
        let share = (room / (lengths.len() - index)).max(SHORTEST);
        if *length > share {
            return share;
        }
        room = room.saturating_sub(*length);
    }
    usize::MAX
}

/// Rewrites the project's guide copies when their text differs from this
/// build's and says what it wrote; a copy that differs only in line endings
/// (a CRLF checkout) counts as current. A Renium project that has none yet gets
/// them from a command of an agent, unless that `only_reads`.
pub(crate) fn refresh_outdated_agent_instructions(
    project: Option<&Path>,
    only_reads: bool,
) -> Result<Option<String>> {
    let Some(root) = agent_files_root(project)? else {
        return Ok(None);
    };
    let had_guides = root.join(PROJECT_INSTRUCTIONS_FILE).exists();
    let adds = || {
        let is_ours = config::renium_project_file(&root)
            .is_ok_and(|project| project.is_some() || root.join(EXPERIENCE_FILE).is_file());
        !only_reads && is_ours && Guides::of(&root).adds(an_agent_runs_this())
    };
    if !had_guides && !adds() || has_newer_guides(&root) {
        return Ok(None);
    }
    let same_text = |path: &Path, expected: &[u8]| {
        fs::read(path).is_ok_and(|contents| same_but_for_returns(&contents, expected))
    };
    let comparing = crate::app::profile::span("agent files compared");
    let mut changed = Vec::new();
    // It names the revision of all guides and is written after them, so beside a
    // current one their sizes tell, which a listing has: asking for each file
    // takes 10 ms on Windows.
    let current = same_text(
        &root.join(PROJECT_INSTRUCTIONS_FILE),
        &agent_instructions()?,
    );
    if !current {
        changed.push(PROJECT_INSTRUCTIONS_FILE.to_string());
    }
    let folder = root.join(PROJECT_GUIDES_DIRECTORY);
    let sizes = [folder.join(BEST_PRACTICES_DIRECTORY), folder.clone()]
        .iter()
        .filter_map(|folder| fs::read_dir(folder).ok())
        .flatten()
        .filter_map(|file| {
            let file = file.ok()?;
            Some((file.path(), file.metadata().ok()?.len() as usize))
        })
        .collect::<BTreeMap<_, _>>();
    let same_size = |path: &Path, expected: &[u8]| {
        let lines = expected.iter().filter(|byte| **byte == b'\n').count();
        let size = sizes.get(path);
        size.is_some_and(|size| [expected.len(), expected.len() + lines].contains(size))
    };
    for (name, contents) in agent_guides()? {
        let path = folder.join(&name);
        if !(current && same_size(&path, &contents) || same_text(&path, &contents)) {
            changed.push(format!(
                "{PROJECT_GUIDES_DIRECTORY}/{}",
                name.to_string_lossy()
            ));
        }
    }
    if claude_pointer_outdated(&root) {
        changed.push("CLAUDE.md".to_string());
    }
    drop(comparing);
    if changed.is_empty() {
        return Ok(None);
    }
    refresh_agent_instructions(&root)?;
    Ok(Some(match changed.len() {
        _ if !had_guides => {
            format!(
                "added the agent guides {PROJECT_INSTRUCTIONS_FILE} and {PROJECT_GUIDES_DIRECTORY}/"
            )
        }
        1 | 2 => format!(
            "updated {}; reread before the next Renium step",
            changed.join(", ")
        ),
        count => format!(
            "updated {count} agent guides; reread {PROJECT_INSTRUCTIONS_FILE} before the next Renium step"
        ),
    }))
}

/// Whether a newer Renium wrote the guides, as a teammate may have: two
/// versions in one repository would rewrite each other's in turn.
fn has_newer_guides(root: &Path) -> bool {
    let text = fs::read_to_string(root.join(PROJECT_INSTRUCTIONS_FILE)).unwrap_or_default();
    let version = |text| semver::Version::parse(text).ok();
    agent_instruction_version(&text).and_then(version) > version(env!("CARGO_PKG_VERSION"))
}

/// The folder that holds the guide copies and the map of the project
/// `project` or the current directory belongs to.
fn agent_files_root(project: Option<&Path>) -> Result<Option<PathBuf>> {
    let current = env::current_dir().context("Failed to locate the current directory")?;
    let loaded = no_place_chosen(config::try_load_project(project, Some(&current)))?;
    let root = loaded.map(|loaded| loaded.root);
    Ok(find_experience_root(root.as_deref().unwrap_or(&current))?.or(root))
}

/// Whether two texts are the same whatever their line endings.
fn same_but_for_returns(one: &[u8], other: &[u8]) -> bool {
    let [one_kept, other_kept] =
        [one, other].map(|text| text.iter().filter(|byte| **byte != b'\r'));
    one == other || one_kept.eq(other_kept)
}

const EMBEDDED_AGENT_INSTRUCTIONS: &str = include_str!("../../../renium-agents.md");
pub(crate) const EMBEDDED_AGENT_GUIDES: &[(&str, &str)] = &[
    (
        "best-practices/debugging.md",
        include_str!("../../../renium-guides/best-practices/debugging.md"),
    ),
    (
        "best-practices/effects.md",
        include_str!("../../../renium-guides/best-practices/effects.md"),
    ),
    (
        "best-practices/gameplay.md",
        include_str!("../../../renium-guides/best-practices/gameplay.md"),
    ),
    (
        "best-practices/performance.md",
        include_str!("../../../renium-guides/best-practices/performance.md"),
    ),
    (
        "best-practices/refactoring.md",
        include_str!("../../../renium-guides/best-practices/refactoring.md"),
    ),
    (
        "best-practices/saves.md",
        include_str!("../../../renium-guides/best-practices/saves.md"),
    ),
    (
        "best-practices/security.md",
        include_str!("../../../renium-guides/best-practices/security.md"),
    ),
    (
        "best-practices/ui.md",
        include_str!("../../../renium-guides/best-practices/ui.md"),
    ),
    (
        "best-practices/world.md",
        include_str!("../../../renium-guides/best-practices/world.md"),
    ),
    (
        "native-compatibility.md",
        include_str!("../../../renium-guides/native-compatibility.md"),
    ),
    (
        "advanced.md",
        include_str!("../../../renium-guides/advanced.md"),
    ),
    (
        "bug-reports.md",
        include_str!("../../../renium-guides/bug-reports.md"),
    ),
    (
        "capture-device.md",
        include_str!("../../../renium-guides/capture-device.md"),
    ),
    (
        "configuration.md",
        include_str!("../../../renium-guides/configuration.md"),
    ),
    (
        "data-inspect.md",
        include_str!("../../../renium-guides/data-inspect.md"),
    ),
    (
        "data-properties.md",
        include_str!("../../../renium-guides/data-properties.md"),
    ),
    ("data.md", include_str!("../../../renium-guides/data.md")),
    ("input.md", include_str!("../../../renium-guides/input.md")),
    ("links.md", include_str!("../../../renium-guides/links.md")),
    (
        "network.md",
        include_str!("../../../renium-guides/network.md"),
    ),
    (
        "opencloud-assets.md",
        include_str!("../../../renium-guides/opencloud-assets.md"),
    ),
    (
        "opencloud-resources.md",
        include_str!("../../../renium-guides/opencloud-resources.md"),
    ),
    (
        "opencloud.md",
        include_str!("../../../renium-guides/opencloud.md"),
    ),
    (
        "performance-profiler.md",
        include_str!("../../../renium-guides/performance-profiler.md"),
    ),
    (
        "performance.md",
        include_str!("../../../renium-guides/performance.md"),
    ),
    (
        "playtest.md",
        include_str!("../../../renium-guides/playtest.md"),
    ),
    (
        "plugins.md",
        include_str!("../../../renium-guides/plugins.md"),
    ),
    (
        "projects.md",
        include_str!("../../../renium-guides/projects.md"),
    ),
    (
        "publishing.md",
        include_str!("../../../renium-guides/publishing.md"),
    ),
    (
        "publishing-validation.md",
        include_str!("../../../renium-guides/publishing-validation.md"),
    ),
    (
        "runtime.md",
        include_str!("../../../renium-guides/runtime.md"),
    ),
    ("rojo.md", include_str!("../../../renium-guides/rojo.md")),
    ("sync.md", include_str!("../../../renium-guides/sync.md")),
];

fn agent_instructions() -> Result<Vec<u8>> {
    let version = agent_instruction_version(EMBEDDED_AGENT_INSTRUCTIONS)
        .context("The embedded agent instructions are missing their Renium version marker")?;
    if version != env!("CARGO_PKG_VERSION") {
        bail!(
            "The embedded agent instructions carry version {version}, but this executable is version {}",
            env!("CARGO_PKG_VERSION")
        );
    }
    let mut contents = EMBEDDED_AGENT_INSTRUCTIONS.as_bytes().to_vec();
    if !contents.ends_with(b"\n") {
        contents.push(b'\n');
    }
    contents.extend_from_slice(
        format!(
            "<!-- renium-instructions: {} -->\n",
            env!("RENIUM_INSTRUCTIONS_REVISION")
        )
        .as_bytes(),
    );
    Ok(contents)
}

pub(crate) fn agent_instruction_version(contents: &str) -> Option<&str> {
    contents
        .lines()
        .next()?
        .strip_prefix(AGENT_VERSION_PREFIX)?
        .strip_suffix(AGENT_VERSION_SUFFIX)
}

/// The name and text of every guide.
#[cfg(test)]
pub(crate) fn guide_texts() -> impl Iterator<Item = (&'static str, &'static str)> {
    let main = [("RENIUM.md", EMBEDDED_AGENT_INSTRUCTIONS)];
    main.into_iter()
        .chain(EMBEDDED_AGENT_GUIDES.iter().copied())
}

pub(crate) fn embedded_guide_names() -> Vec<&'static str> {
    EMBEDDED_AGENT_GUIDES
        .iter()
        .map(|(name, _)| name.trim_end_matches(".md"))
        .collect()
}

fn agent_guides() -> Result<Vec<(PathBuf, Vec<u8>)>> {
    Ok(EMBEDDED_AGENT_GUIDES
        .iter()
        .map(|(name, contents)| (PathBuf::from(name), contents.as_bytes().to_vec()))
        .collect())
}

fn merged_instruction_file(path: &Path) -> Result<Vec<u8>> {
    let is_claude = path.file_name() == Some(OsStr::new("CLAUDE.md"));
    let pointer = if is_claude {
        CLAUDE_POINTER
    } else {
        AGENT_POINTER
    };
    if !path.is_file() {
        return Ok(pointer.as_bytes().to_vec());
    }
    let saved =
        fs::read_to_string(path).with_context(|| format!("Failed to read {}", path.display()))?;
    if is_claude && mentions_agents_file(&saved) {
        return Ok(saved.into_bytes());
    }
    // The pointer has more than one line, so a file saved with CRLF holds it
    // with CRLF inside: it is matched on LF text and written back in the
    // file's own line endings.
    let current = saved.replace("\r\n", "\n");
    let merged = merged_instruction_text(&current, pointer, is_claude);
    if merged == current {
        return Ok(saved.into_bytes());
    }
    Ok(if saved.contains("\r\n") {
        merged.replace('\n', "\r\n")
    } else {
        merged
    }
    .into_bytes())
}

fn merged_instruction_text(current: &str, pointer: &str, is_claude: bool) -> String {
    if current.contains(pointer.trim_end()) {
        return current.to_string();
    }
    if is_claude && current.contains(claude_pointer_without_map()) {
        return current.replace(claude_pointer_without_map(), CLAUDE_POINTER.trim_end());
    }
    if is_claude && current.contains(AGENT_POINTER.trim_end()) {
        return current.replace(AGENT_POINTER.trim_end(), CLAUDE_POINTER.trim_end());
    }
    let old_generated = current
        .trim_end()
        .lines()
        .next_back()
        .is_some_and(is_old_agent_marker);
    if old_generated {
        return pointer.to_string();
    }
    let mut merged = current.to_string();
    if !merged.is_empty() && !merged.ends_with('\n') {
        merged.push('\n');
    }
    if !merged.is_empty() && !merged.ends_with("\n\n") {
        merged.push('\n');
    }
    merged.push_str(pointer);
    merged
}

/// The import pointer as earlier versions wrote it: the guide alone, before
/// the project map joined it as the pointer's last line.
fn claude_pointer_without_map() -> &'static str {
    let pointer = CLAUDE_POINTER.trim_end();
    pointer
        .rsplit_once('\n')
        .map_or(pointer, |(guide, _)| guide)
}

/// A CLAUDE.md that still carries the read-me pointer instead of the import,
/// or the import without the project map.
fn claude_pointer_outdated(root: &Path) -> bool {
    fs::read_to_string(root.join("CLAUDE.md")).is_ok_and(|text| {
        let text = text.replace("\r\n", "\n");
        !mentions_agents_file(&text)
            && !text.contains(CLAUDE_POINTER.trim_end())
            && (text.contains(AGENT_POINTER.trim_end())
                || text.contains(claude_pointer_without_map()))
    })
}

fn mentions_agents_file(text: &str) -> bool {
    text.as_bytes()
        .windows(b"agents.md".len())
        .any(|window| window.eq_ignore_ascii_case(b"agents.md"))
}

fn is_old_agent_marker(line: &str) -> bool {
    let Some(version) = line.strip_prefix("renium-") else {
        return false;
    };
    let mut parts = version.split('.');
    (0..3).all(|_| {
        parts
            .next()
            .is_some_and(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
    }) && parts.next().is_none()
}

fn should_update_instruction_file(path: &Path, replacement: &[u8]) -> Result<bool> {
    let name = path.file_name().and_then(OsStr::to_str);
    if name != Some("AGENTS.md")
        && name != Some("CLAUDE.md")
        && name != Some(PROJECT_INSTRUCTIONS_FILE)
    {
        return Ok(false);
    }
    let current = fs::read(path).with_context(|| format!("Failed to read {}", path.display()))?;
    Ok(current != replacement)
}

/// Builds the project once, and gives what the file lacks or holds beside the
/// project's files.
pub(crate) fn build_once(
    loaded: &LoadedProject,
    args: &BuildArgs,
    output: &Path,
    emit: bool,
    changed_sources: Option<&[PathBuf]>,
) -> Result<Option<String>> {
    run_optional_toolchains(loaded, args)?;
    let projection = if args.wally == ToolPolicy::Never {
        if let Some(changed_sources) = changed_sources {
            config::stage_project_cached(loaded, changed_sources)?
        } else {
            config::stage_to_build(loaded)?
        }
    } else {
        config::stage_to_build(loaded)?
    };
    let is_followed = !loaded.shares_with_rojo() && loaded.root.join("sourcemap.json").exists();
    if args.sourcemap || is_followed {
        crate::project::sourcemap::generate_project_sourcemap_for_projection(loaded, &projection)?;
    }
    let extension = output
        .extension()
        .and_then(OsStr::to_str)
        .unwrap_or(if args.plugin.is_some() {
            "rbxm"
        } else {
            "rbxl"
        })
        .to_ascii_lowercase();
    let model_output = matches!(extension.as_str(), "rbxm" | "rbxmx");
    let command_target = args
        .target
        .as_ref()
        .map(|target| config::ProjectTarget::Shorthand(target.clone()));
    if !model_output && command_target.is_some() {
        bail!("--target exports one subtree, so the output must end in .rbxm or .rbxmx");
    }
    let build_target = command_target
        .as_ref()
        .or(loaded.project.build_target.as_ref())
        .filter(|_| model_output);
    if model_output && build_target.is_none() {
        bail!(
            "Model and plugin builds require --target or project buildTarget so one subtree is exported"
        );
    }
    let unbuilt = match model_output {
        true => None,
        false if loaded.shares_with_rojo() => None,
        false => config::unbuilt_sources_note(loaded, &projection)?,
    };
    let folders = projection.service_folders()?;
    let is_empty_place = folders.is_empty() && !model_output && loaded.shares_with_rojo();
    if folders.is_empty() && !is_empty_place {
        bail!(config::nothing_to_build(
            &loaded.root.join(&loaded.project.source_root),
            unbuilt
        ));
    }
    let (instances, warning) = match extension.as_str() {
        "rbxm" | "rbxmx" => {
            let target = build_target.context("The build target is missing")?;
            crate::rbx::model::build_project_model(projection.stores(), target, output)?
        }
        "rbxl" | "rbxlx" if is_empty_place => {
            let place = rbx_dom_weak::WeakDom::new(rbx_dom_weak::InstanceBuilder::new("DataModel"));
            RbxPlaceFormat::from_path(output)?.write(output, &place, &[])?;
            (0, None)
        }
        "rbxl" | "rbxlx" => {
            let format = RbxPlaceFormat::from_path(output)?;
            let services = folders
                .iter()
                .filter_map(|folder| folder.file_name()?.to_str().map(str::to_string))
                .filter(|name| !name.starts_with('.'))
                .collect();
            let mut place = ProjectPlace::build(&loaded.root, projection.stores(), services, None)?;
            place.notes.extend(unbuilt);
            place.notes.extend(behind_shared_note(&loaded.root)?);
            let instances = place.write(&loaded.root, output, format)?;
            (
                instances,
                (!place.notes.is_empty()).then(|| place.notes.join("\n")),
            )
        }
        _ => bail!("Build output must end in .rbxl, .rbxlx, .rbxm, or .rbxmx"),
    };
    if emit {
        crate::app::output::emit_with_warning(
            json!({
                "ok": true,
                "output": output,
                "format": extension,
                "instances": instances,
            }),
            format!("Built {}", output.display()),
            warning.clone(),
        )?;
    }
    Ok(warning)
}

fn run_optional_toolchains(loaded: &LoadedProject, args: &BuildArgs) -> Result<()> {
    let wally_manifest = loaded.root.join("wally.toml");
    if should_run_tool(args.wally, wally_manifest.is_file()) {
        if !wally_manifest.is_file() {
            bail!("--wally always requires {}", wally_manifest.display());
        }
        let synced = sync_wally_packages_result(SyncWallyPackagesArgs {
            project: ProjectSourceArgs {
                project_root: loaded.root.clone(),
                src_root: loaded.project.source_root.clone(),
            },
            manifest: PathBuf::from("wally.toml"),
            wally_path: "wally".to_string(),
            packages_dir: PathBuf::from("Packages"),
            target_service: None,
            target_name: None,
            realms: ["shared", "server", "dev"].map(str::to_string).to_vec(),
            server_packages_dir: PathBuf::from("ServerPackages"),
            server_target_service: None,
            server_target_name: None,
            dev_packages_dir: PathBuf::from("DevPackages"),
            dev_target_service: None,
            dev_target_name: None,
            force: false,
            skip_install: false,
            update: None,
            details: false,
            pretty: false,
        });
        let has_packages = || {
            ["Packages", "ServerPackages", "DevPackages"]
                .iter()
                .any(|name| loaded.root.join(name).is_dir())
        };
        match synced {
            Err(error)
                if args.wally == ToolPolicy::Auto
                    && error.is::<WallyMissing>()
                    && has_packages() =>
            {
                crate::log_global(
                    3,
                    format_args!(
                        "[renium] Wally is not installed, so the build has the packages the project already has; `rbx wally --skip-install` imports a packages folder that the project does not map"
                    ),
                );
            }
            synced => {
                synced?;
            }
        }
    }
    let package = loaded.root.join("package.json");
    let roblox_ts_detected = package_uses_roblox_ts(&package)?;
    if should_run_tool(args.typescript, roblox_ts_detected) {
        if !package.is_file() {
            bail!("--ts always requires {}", package.display());
        }
        compile_roblox_ts(loaded)?;
    }
    Ok(())
}

fn compile_roblox_ts(loaded: &LoadedProject) -> Result<()> {
    let (executable, command_args) = roblox_ts_command(loaded, false)?;
    run_checked(
        child_command(executable)
            .args(command_args)
            .current_dir(&loaded.root),
        "roblox-ts build",
    )
}

/// The files of a diagnostics bundle: a `.zip` path gets one archive, any
/// other path a folder holding the same files.
fn doctor_bundle_files(
    result: &Value,
    project_path: Option<&Path>,
) -> Result<Vec<(String, Vec<u8>)>> {
    let mut files = vec![(
        "doctor.json".to_string(),
        (serde_json::to_string_pretty(result)? + "\n").into_bytes(),
    )];
    if let Some(project_path) = project_path {
        files.push((
            PROJECT_FILE_NAME.to_string(),
            fs::read_to_string(project_path)?.into_bytes(),
        ));
    }
    let environment = json!({
        "os": env::consts::OS,
        "arch": env::consts::ARCH,
        "version": crate::app::build::VERSION,
        "gitHash": crate::app::build::GIT_HASH,
    });
    files.push((
        "environment.json".to_string(),
        (serde_json::to_string_pretty(&environment)? + "\n").into_bytes(),
    ));
    Ok(files)
}

fn write_doctor_bundle(path: &Path, result: &Value, project_path: Option<&Path>) -> Result<()> {
    let files = doctor_bundle_files(result, project_path)?;
    if path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
    {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }
        return crate::app::report::write_zip(path, &files);
    }
    fs::create_dir_all(path)?;
    let bundled_project = path.join(PROJECT_FILE_NAME);
    if project_path.is_none() && bundled_project.exists() {
        fs::remove_file(&bundled_project)
            .with_context(|| format!("Failed to remove {}", bundled_project.display()))?;
    }
    for (name, bytes) in &files {
        atomic_write_file(&path.join(name), bytes)?;
    }
    Ok(())
}

fn docs_topic(topic: &str, roblox: impl FnOnce(&str) -> Result<String>) -> Result<String> {
    let topic = topic.trim();
    let topic = topic.strip_prefix("rbx ").unwrap_or(topic);
    let needle = match topic {
        "" => "guides".into(),
        topic => topic.to_ascii_lowercase(),
    };
    let guide = needle.replace('\\', "/");
    let guide = guide.trim_start_matches("renium/").trim_end_matches(".md");
    match guide {
        "readme" => return Ok(CLI_DOCS.to_string()),
        "renium" => return Ok(EMBEDDED_AGENT_INSTRUCTIONS.to_string()),
        _ => {}
    }
    let guide = format!("{guide}.md");
    if let Some((_, contents)) = EMBEDDED_AGENT_GUIDES
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(&guide))
    {
        return Ok((*contents).to_string());
    }
    if let Some(topic) = topic.strip_prefix("roblox ") {
        return roblox(topic);
    }
    let roblox_class = topic.starts_with(|first: char| first.is_ascii_uppercase())
        && !topic.contains(' ')
        && rbx_reflection_database::get()
            .is_ok_and(|database| database.classes.contains_key(topic));
    let mut own = DocsAnswer::default();
    if !roblox_class && !topic.is_empty() {
        own = docs_for_job(topic);
    }
    // A name in a recording is no page of Roblox's documentation.
    let scope = topic
        .split_whitespace()
        .find_map(crate::studio::automation::named_scope);
    if let Some(scope) = scope {
        own.commands = format!("rbx perf means:\n{scope}\n\n{}", own.commands);
        own.is_whole |= topic.starts_with(|first: char| first.is_lowercase());
    }
    if own.is_whole {
        return Ok(own.commands + &own.section);
    }
    let commands = own.commands + &own.pointer;
    let lines = CLI_DOCS.lines().collect::<Vec<_>>();
    let Some(start) = lines
        .iter()
        .position(|line| {
            line.starts_with('#') && line.to_ascii_lowercase().contains(&format!(" {needle}"))
        })
        .filter(|_| !roblox_class)
    else {
        return match roblox(topic) {
            Err(_) if !(commands.is_empty() && own.section.is_empty()) => {
                Ok(commands + &own.section)
            }
            found => Ok(commands + &found?),
        };
    };
    let level = lines[start].chars().take_while(|ch| *ch == '#').count();
    let end = lines
        .iter()
        .enumerate()
        .skip(start + 1)
        .find(|(_, line)| {
            let next_level = line.chars().take_while(|ch| *ch == '#').count();
            next_level > 0 && next_level <= level
        })
        .map_or(lines.len(), |(index, _)| index);
    Ok(commands + &lines[start..end].join("\n") + "\n")
}

/// What Renium says itself on a question to `rbx docs`.
#[derive(Default)]
struct DocsAnswer {
    /// The commands for the job, a line each.
    commands: String,
    /// The section of the guides on it and the commands that print more.
    section: String,
    /// A line that only names the sections, for a question that is more likely
    /// about Roblox.
    pointer: String,
    /// Whether the commands and the section are the whole answer.
    is_whole: bool,
}

fn docs_for_job(topic: &str) -> DocsAnswer {
    let root = crate::cli::command();
    let (lines, whole) = crate::cli::jobs::asked(&root, topic);
    let kind = crate::cli::jobs::kind_of_work(topic)
        .filter(|_| topic.split_whitespace().nth(1).is_some())
        .map(|kind| format!("rbx docs best-practices/{kind}: how to do this kind of work well\n"));
    let mut answer = DocsAnswer {
        commands: lines
            .iter()
            .map(|line| format!("rbx {line}: {}\n", crate::cli::jobs::about(&root, line)))
            .chain(kind)
            .collect(),
        is_whole: whole,
        ..DocsAnswer::default()
    };
    if !answer.commands.is_empty() {
        answer.commands.push('\n');
    }
    let one_name = !topic.contains(' ') && topic.starts_with(|first: char| first.is_uppercase());
    let found = Some(topic)
        .filter(|_| !one_name && !crate::cli::jobs::names_an_api(topic))
        .and_then(|topic| crate::cli::guides::find(topic, (&lines, whole), EMBEDDED_AGENT_GUIDES));
    if let Some(found) = found {
        answer.is_whole |= found.by_name || crate::cli::guides::is_ours(topic);
        let (first, others) = found.calls.split_first().expect("the section found is one");
        answer.section = format!("rbx docs {first}\n{}\n", found.text);
        if !others.is_empty() {
            let others = others.iter().map(|call| format!("`rbx docs {call}`"));
            let others = others.collect::<Vec<_>>().join(", ");
            answer.section.push_str(&format!("Also: {others}\n"));
        }
        if found.sure {
            answer.pointer = format!("Renium's guide on this: `rbx docs {first}`\n\n");
        }
    }
    if answer.is_whole {
        let more = format!("Roblox's own pages on this: rbx docs roblox {topic}\n");
        answer.section.push_str(&more);
    }
    answer
}

fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn daemon_status_values(name: Option<&str>) -> Result<Vec<Value>> {
    let mut result = Vec::new();
    for (path, daemon) in read_daemon_discoveries()? {
        if name.is_some_and(|name| daemon.name != name) {
            continue;
        }
        let alive = daemon.is_running();
        // Another daemon may have taken the port of one that ended.
        let endpoint = daemon_endpoint(&daemon).ok().filter(|_| alive);
        let activity = endpoint.and_then(|address| {
            crate::automation::client::daemon_activity(address, Duration::from_millis(250))
        });
        let responsive = activity.is_some();
        let activity = activity.unwrap_or_default();
        result.push(json!({
            "name": daemon.name,
            "pid": daemon.pid,
            "alive": alive,
            "responsive": responsive,
            "active":activity["active"],
            "gates":activity["gates"],
            "host": daemon.host,
            "controlPort": daemon.control_port,
            "bridgePorts": daemon.bridge_ports,
            "discoveryFile": path,
        }));
    }
    Ok(result)
}

fn stop_named_daemon(name: &str, force: bool) -> Result<String> {
    let Some((path, daemon)) = read_daemon_discoveries()?
        .into_iter()
        .find(|(_, daemon)| daemon.name == name)
    else {
        bail!("No daemon named '{name}' was found");
    };
    stop_recorded_daemon(name, &path, &daemon, force)
}

fn stop_recorded_daemon(
    name: &str,
    path: &Path,
    daemon: &DaemonDiscovery,
    force: bool,
) -> Result<String> {
    if !daemon.is_running() {
        crate::daemon::retire_daemon_record(path)?;
        return Ok(format!("Removed stale daemon discovery {}", path.display()));
    }
    let mut cut_off = String::new();
    if !force {
        let activity = daemon_endpoint(daemon).ok().and_then(|endpoint| {
            crate::automation::client::daemon_activity(endpoint, Duration::from_secs(5))
        });
        let activity = activity.with_context(|| {
            format!("Daemon '{name}' does not answer; `rbx dm stop {name} --force` ends it")
        })?;
        if let Some(active) = activity["active"].as_array().filter(|a| !a.is_empty()) {
            let serving = crate::automation::client::serving(active);
            cut_off = format!(" and cut off {serving}, which may be half done");
        }
    }
    terminate_recorded_daemon(daemon.pid)?;
    // A daemon finishing a Studio request exits after that request; a busy
    // studio-status alone can take a few seconds.
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && daemon.is_running() {
        thread::sleep(Duration::from_millis(50));
    }
    if daemon.is_running() {
        bail!("Daemon '{name}' did not exit within five seconds");
    }
    if path.exists() {
        crate::daemon::retire_daemon_record(path)?;
    }
    Ok(format!("Stopped daemon '{name}'{cut_off}"))
}

#[cfg(test)]
mod daemon_record_tests {
    use std::cell::Cell;
    use std::net::TcpStream;

    use super::*;

    /// A process with the record of a daemon, whose port gives `answers` one
    /// after the other, each after `delay`. It ends with the one that says so.
    fn stand_in(
        answers: Vec<Value>,
        delay: Duration,
    ) -> (DaemonDiscovery, thread::JoinHandle<usize>) {
        use std::io::{BufRead, BufReader, Write};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut process = crate::tests::support::sleeper();
        let daemon = DaemonDiscovery {
            name: "stand-in".to_string(),
            host: "127.0.0.1".to_string(),
            control_port: listener.local_addr().unwrap().port(),
            bridge_ports: Vec::new(),
            pid: process.id(),
            process_start_identity: crate::app::update::process_start_identity(process.id()),
        };
        let serves = thread::spawn(move || {
            let mut asked = 0;
            for answer in answers {
                let mut line = String::new();
                let stream = loop {
                    if let Ok((stream, _)) = listener.accept() {
                        stream.set_nonblocking(false).unwrap();
                        BufReader::new(&stream).read_line(&mut line).unwrap();
                        // Whether it listens is asked without a word.
                        if !line.is_empty() {
                            break stream;
                        }
                        continue;
                    }
                    if process.try_wait().unwrap().is_some() {
                        return asked;
                    }
                    thread::sleep(Duration::from_millis(1));
                };
                let id = serde_json::from_str::<Value>(&line).unwrap()["id"].as_u64();
                let id = id.unwrap();
                thread::sleep(delay);
                asked += 1;
                let ends = answer["ends"] == true;
                let told = crate::automation::Response::success(id, Instant::now(), answer);
                let line = serde_json::to_string(&told).unwrap() + "\n";
                (&stream).write_all(line.as_bytes()).unwrap();
                if ends {
                    process.kill().unwrap();
                }
            }
            process.wait().unwrap();
            asked
        });
        (daemon, serves)
    }

    #[test]
    fn an_update_lets_commands_finish_and_names_what_it_cuts_off() {
        if !crate::tests::support::runs_in_its_own_process(
            "project::workflows::daemon_record_tests::an_update_lets_commands_finish_and_names_what_it_cuts_off",
        ) {
            return;
        }
        // The stand-ins get keys as daemons do, in a folder of their own.
        let home = crate::tests::support::temp_dir("update-keys");
        for name in ["HOME", "XDG_DATA_HOME", "LOCALAPPDATA"] {
            unsafe { std::env::set_var(name, &home) };
        }
        let authorize = |daemon: &DaemonDiscovery| {
            crate::automation::authorization::Authority::initialize(daemon.control_port).unwrap();
        };
        let busy = json!({ "ends": false, "active": [{ "op": "luau", "seconds": 3 }] });
        let answers = vec![busy.clone(), busy.clone(), json!({ "ends": true })];
        let (daemon, serves) = stand_in(answers, Duration::ZERO);
        authorize(&daemon);
        let deadline = Instant::now() + Duration::from_secs(20);
        assert_eq!(let_finish(&daemon, deadline), None);
        assert_eq!(serves.join().unwrap(), 3);

        let (daemon, serves) = stand_in(vec![busy], Duration::ZERO);
        authorize(&daemon);
        let cut = let_finish(&daemon, Instant::now()).unwrap();
        assert_eq!(cut, "`l` (3 s)");
        terminate_recorded_daemon(daemon.pid).unwrap();
        serves.join().unwrap();
    }

    #[test]
    fn all_daemons_are_stopped_at_once() {
        let name = "project::workflows::daemon_record_tests::all_daemons_are_stopped_at_once";
        if !crate::tests::support::runs_for_a_new_user(name) {
            return;
        }
        let file = crate::daemon::daemon_discovery_paths().remove(0);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let running = ["daemon.json", "daemon-other.json"].map(|name| {
            let (daemon, serves) = stand_in(vec![json!({})], Duration::ZERO);
            let record = file.with_file_name(name);
            let written = json!({
                "name": name, "host": daemon.host, "controlPort": daemon.control_port,
                "pid": daemon.pid, "processStartIdentity": daemon.process_start_identity,
            });
            fs::write(&record, written.to_string()).unwrap();
            (record, daemon.pid, serves)
        });
        let stopped = crate::app::output::capture_json_output(|| stop_all_daemons(true)).unwrap();
        assert_eq!(
            stopped,
            json!({ "ok": true, "stopped": ["daemon-other.json", "daemon.json"] })
        );
        for (record, pid, serves) in running {
            assert_eq!(serves.join().unwrap(), 0);
            assert!(!record.exists() && !crate::daemon::is_process_alive(pid));
        }
    }

    #[test]
    fn a_process_counts_as_new_from_its_start_on() {
        let mut process = crate::tests::support::sleeper();
        assert!(is_new(process.id()));
        process.kill().unwrap();
        process.wait().unwrap();
        assert!(!is_new(process.id()));
    }

    #[test]
    fn a_daemon_that_is_slow_to_answer_is_stopped_all_the_same() {
        let (daemon, serves) = stand_in(vec![json!({ "active": [] })], Duration::from_millis(2500));
        let record = crate::tests::support::temp_dir("slow-daemon").join("daemon-stand-in.json");
        fs::write(&record, "{}").unwrap();
        let told = stop_recorded_daemon("stand-in", &record, &daemon, false).unwrap();
        assert_eq!(told, "Stopped daemon 'stand-in'");
        assert!(!record.exists());
        serves.join().unwrap();
    }

    #[test]
    fn a_record_whose_pid_belongs_to_another_process_is_stale() {
        let mut other = crate::tests::support::sleeper();
        let pid = other.id();
        let record = |identity: Option<String>| DaemonDiscovery {
            name: "stale".to_string(),
            host: "127.0.0.1".to_string(),
            control_port: 1,
            bridge_ports: Vec::new(),
            pid,
            process_start_identity: identity,
        };
        let root = crate::tests::support::temp_dir("stale-daemon-record");
        let path = root.join("daemon-stale.json");
        fs::write(&path, "{}").unwrap();
        let reused = record(Some("the start of the daemon that exited".to_string()));
        let detail = stop_recorded_daemon("stale", &path, &reused, true).unwrap();
        let survived = other.try_wait().unwrap().is_none();
        let own = record(crate::app::update::process_start_identity(pid)).is_running();
        other.kill().unwrap();
        other.wait().unwrap();
        fs::remove_dir_all(&root).unwrap();
        assert!(survived, "the unrelated process was stopped: {detail}");
        assert!(
            detail.starts_with("Removed stale daemon discovery"),
            "{detail}"
        );
        assert!(!reused.is_running());
        assert!(!record(None).is_running());
        assert!(own);
    }

    #[test]
    fn a_visitor_who_leaves_or_says_nothing_costs_the_docs_server_only_its_answer() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        // More than a connection holds, so that one who left is noticed.
        let guide = "guide ".repeat(4 << 20);
        let page = guide.clone();
        let serves = thread::spawn(move || {
            serve_page(&listener, page.as_bytes(), Duration::from_millis(300));
        });
        drop(TcpStream::connect(address).unwrap());
        for asks in ["", "GET / HTTP/1.1\r\n\r\n"] {
            let mut visitor = TcpStream::connect(address).unwrap();
            visitor
                .set_read_timeout(Some(Duration::from_secs(20)))
                .unwrap();
            visitor.write_all(asks.as_bytes()).unwrap();
            let mut told = String::new();
            visitor.read_to_string(&mut told).unwrap();
            assert!(told == guide, "{asks:?}: {} bytes", told.len());
        }
        assert!(!serves.is_finished());
    }

    #[test]
    fn a_test_starts_once_the_server_of_the_one_before_has_its_place() {
        let dir = crate::tests::support::temp_dir("test-server-turn");
        let turn = |name, wait: PollWait<'_>| wait_for_turn(&dir, name, "Waiting", wait);
        let starting = turn("test-server.lock", &|_| panic!("no other test starts")).unwrap();
        let other = turn("place-1.lock", &|_| panic!("a turn of its own"));
        assert!(other.is_ok());
        let (starting, waits) = (Cell::new(Some(starting)), Cell::new(0));
        let next = turn("test-server.lock", &|_| {
            waits.set(waits.get() + 1);
            if waits.get() == 3 {
                starting.take();
            }
        });
        assert!(next.is_ok());
        assert!(waits.get() >= 3);
        drop(next);
    }
}

/// By itself: a login over SSH may not use taskkill.
#[cfg(windows)]
fn terminate_recorded_daemon(pid: u32) -> Result<()> {
    crate::studio::input::terminate_studio_process(pid)
}

#[cfg(unix)]
fn terminate_recorded_daemon(pid: u32) -> Result<()> {
    let pid = i32::try_from(pid).context("Daemon PID is outside the supported range")?;
    let result = unsafe { libc::kill(pid, libc::SIGKILL) };
    if result != 0 {
        return Err(std::io::Error::last_os_error()).context("Failed to stop daemon process");
    }
    Ok(())
}

fn stop_all_daemons(force: bool) -> Result<()> {
    crate::daemon::wait_for_starting_daemons();
    let stopped = stop_all_daemons_internal(force)?;
    crate::emit_global_output(
        &json!({ "ok": true, "stopped": stopped }),
        &format!("Stopped {} daemon(s)", stopped.len()),
    )
}

/// How long an update lets the commands that a daemon serves go on. Those that
/// begin meanwhile wait for the update, `update::INSTALL_ENDS_WITHIN` at most.
const LETS_FINISH: Duration = Duration::from_secs(60);

/// Has `daemon` end once it has done what it was asked, or gives what the
/// update cuts off.
fn let_finish(daemon: &DaemonDiscovery, deadline: Instant) -> Option<String> {
    let endpoint = daemon_endpoint(daemon).ok()?;
    let mut note = WaitNote::new();
    while let Some(answer) = crate::automation::client::end_when_served(endpoint) {
        if answer["ends"] == true {
            let ended = Instant::now() + Duration::from_secs(5);
            while daemon.is_running() && Instant::now() < ended {
                thread::sleep(Duration::from_millis(5));
            }
            return None;
        }
        let active = answer["active"].as_array().map_or(&[][..], Vec::as_slice);
        let mut work = crate::automation::client::serving(active);
        if work.is_empty() {
            work = "Live Sync".into();
        }
        if Instant::now() >= deadline {
            return Some(work);
        }
        note.tell(|| format!("[renium] the update waits for {work} to finish"));
        thread::sleep(Duration::from_millis(20));
    }
    None
}

pub(crate) fn stop_all_daemons_for_update() -> Result<()> {
    let discoveries = read_daemon_discoveries()?
        .into_iter()
        .map(|(_, daemon)| daemon)
        .collect::<Vec<_>>();
    let deadline = Instant::now() + LETS_FINISH;
    for daemon in discoveries.iter().filter(|daemon| daemon.is_running()) {
        if let Some(work) = let_finish(daemon, deadline) {
            eprintln!("[renium] warning: the update cut off {work}, which may be half done");
        }
    }
    stop_all_daemons_internal(false)?;
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let recorded_occupied = discoveries.iter().any(|daemon| {
            std::iter::once(daemon.control_port)
                .chain(daemon.bridge_ports.iter().copied())
                .any(|port| {
                    daemon
                        .host
                        .parse::<std::net::IpAddr>()
                        .ok()
                        .is_none_or(|host| TcpListener::bind((host, port)).is_err())
                })
        });
        let fixed_occupied = [8780_u16, 8781, 8782]
            .into_iter()
            .any(|port| TcpListener::bind(("127.0.0.1", port)).is_err());
        if !recorded_occupied && !fixed_occupied {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("Renium daemon ports 8780-8782 are still in use");
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn stop_all_daemons_internal(force: bool) -> Result<Vec<String>> {
    let names = read_daemon_discoveries()?
        .into_iter()
        .map(|(_, daemon)| daemon.name)
        .collect::<BTreeSet<_>>();
    let mut stopped = Vec::new();
    let mut errors = Vec::new();
    for name in names {
        match stop_named_daemon(&name, force) {
            Ok(_) => stopped.push(name),
            Err(error) => errors.push(format!("{name}: {error:#}")),
        }
    }
    if !errors.is_empty() {
        bail!("Some daemons could not be stopped: {}", errors.join("; "));
    }
    Ok(stopped)
}

/// The name and process of every daemon that runs.
pub(crate) fn running_daemons() -> Vec<(String, u32)> {
    read_daemon_discoveries()
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, daemon)| daemon.is_running())
        .map(|(_, daemon)| (daemon.name, daemon.pid))
        .collect()
}

fn read_daemon_discoveries() -> Result<Vec<(PathBuf, DaemonDiscovery)>> {
    let mut paths = BTreeSet::new();
    for path in crate::daemon::daemon_discovery_paths() {
        if let Some(parent) = path.parent()
            && parent.is_dir()
        {
            for entry in fs::read_dir(parent)? {
                let entry = entry?;
                let path = entry.path();
                if path
                    .file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|name| {
                        name == "daemon.json"
                            || (name.starts_with("daemon-") && name.ends_with(".json"))
                    })
                {
                    paths.insert(path);
                }
            }
        }
        paths.insert(path);
    }
    let mut result = Vec::new();
    for path in paths {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<DaemonDiscovery>(&text) else {
            continue;
        };
        result.push((path, value));
    }
    result.sort_by(|left, right| left.1.name.cmp(&right.1.name));
    Ok(result)
}

fn daemon_endpoint(daemon: &DaemonDiscovery) -> Result<SocketAddr> {
    let endpoint = format!("{}:{}", daemon.host, daemon.control_port);
    let address: SocketAddr = endpoint
        .parse()
        .with_context(|| format!("Invalid daemon endpoint {endpoint}"))?;
    if !address.ip().is_loopback() {
        bail!("Daemon endpoint is not loopback: {address}");
    }
    Ok(address)
}

pub(crate) fn resolve_studio_file(
    file: Option<&Path>,
    project: Option<&Path>,
    allow_build: bool,
) -> Result<Option<PathBuf>> {
    let pinned = file
        .is_none()
        .then(crate::studio::target::pinned_place_file)
        .flatten();
    if let Some(file) = file.or(pinned.as_deref()) {
        let file = place_file_path(file);
        if !file.is_file() {
            bail!("Studio file does not exist: {}", file.display());
        }
        if !matches!(
            file.extension()
                .and_then(OsStr::to_str)
                .map(str::to_ascii_lowercase)
                .as_deref(),
            Some("rbxl" | "rbxlx" | "rbxm" | "rbxmx")
        ) {
            let name = file.file_name().and_then(OsStr::to_str).unwrap_or_default();
            if let Some((None, place_id)) = crate::automation::published_place(name) {
                bail!(
                    "Studio files must end in .rbxl, .rbxlx, .rbxm, or .rbxmx; to open place {place_id} rather than this file, pass UNIVERSE_ID:{place_id}"
                );
            }
            bail!("Studio files must end in .rbxl, .rbxlx, .rbxm, or .rbxmx");
        }
        return Ok(Some(file));
    }
    let loaded = config::load_project(project, None)?;
    config::validate_project(&loaded)?;
    let mut candidates = Vec::new();
    for entry in WalkDir::new(&loaded.root)
        .into_iter()
        .filter_entry(|entry| {
            !matches!(
                entry.file_name().to_str(),
                Some(".git" | ".renium" | "node_modules" | "snapshots")
            )
        })
    {
        let entry = entry?;
        if entry.file_type().is_file() && {
            let path = entry.path();
            matches!(
                path.extension()
                    .and_then(OsStr::to_str)
                    .map(str::to_ascii_lowercase)
                    .as_deref(),
                Some("rbxl" | "rbxlx" | "rbxm" | "rbxmx")
            )
        } {
            candidates.push(entry.into_path());
        }
    }
    candidates.sort();
    if candidates.len() > 1 {
        let top_level = candidates
            .iter()
            .filter(|path| path.parent() == Some(loaded.root.as_path()))
            .cloned()
            .collect::<Vec<_>>();
        if top_level.len() == 1 {
            return Ok(top_level.into_iter().next());
        }
    }
    if candidates.len() == 1 {
        return Ok(Some(candidates.remove(0)));
    }
    if !candidates.is_empty() {
        bail!(
            "More than one Studio file exists under {}: {}",
            loaded.root.display(),
            candidates
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    let output = loaded.root.join(".renium/build/studio.rbxl");
    if !allow_build {
        return Ok(None);
    }
    build_once(
        &loaded,
        &BuildArgs {
            sourcemap: !loaded.shares_with_rojo(),
            ..BuildArgs::of(&loaded, &output)
        },
        &output,
        false,
        None,
    )?;
    Ok(Some(output))
}

pub(crate) fn studio_executable() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        newest_studio_executable(installed_versions())
    }
    #[cfg(target_os = "macos")]
    {
        let studio = crate::studio::native::serializer::setup_studio_patch(false)?;
        Ok(studio.join("Contents/MacOS/RobloxStudio"))
    }
    #[cfg(target_os = "linux")]
    vinegar::launcher(&env::var_os("PATH").unwrap_or_default()).map_err(|error| {
        let container = ["/.dockerenv", "/run/.containerenv"];
        if container.iter().any(|mark| Path::new(mark).exists()) {
            anyhow::anyhow!("This is a container, and Studio runs outside it. Files can be edited here; for Studio register Renium of that computer over SSH, as `rbx docs advanced` says")
        } else {
            error
        }
    })
}

#[cfg(windows)]
fn installed_versions() -> impl Iterator<Item = PathBuf> {
    ["LOCALAPPDATA", "ProgramFiles", "ProgramFiles(x86)"]
        .into_iter()
        .filter_map(env::var_os)
        .map(|root| PathBuf::from(root).join("Roblox/Versions"))
}

#[cfg(target_os = "linux")]
fn installed_versions() -> impl Iterator<Item = PathBuf> {
    vinegar::folders().map(|vinegar| vinegar.join("versions"))
}

/// The files that Roblox Studio brings along, also where only Renium Studio
/// has fetched it.
#[cfg(not(target_os = "macos"))]
pub(crate) fn studio_content() -> Result<PathBuf> {
    let versions = installed_versions().chain(crate::studio::renium::fetched_versions());
    Ok(newest_studio_executable(versions)?.with_file_name("content"))
}

#[cfg(not(target_os = "macos"))]
fn newest_studio_executable(versions: impl IntoIterator<Item = PathBuf>) -> Result<PathBuf> {
    let mut newest = None;
    for root in versions {
        let entries = match fs::read_dir(&root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("Failed to inspect {}", root.display()));
            }
        };
        for entry in entries {
            let path = entry?.path().join("RobloxStudioBeta.exe");
            if !path.is_file() {
                continue;
            }
            let modified = fs::metadata(&path)?.modified()?;
            if newest.as_ref().is_none_or(|(time, _)| modified > *time) {
                newest = Some((modified, path));
            }
        }
    }
    newest
        .map(|(_, path)| path)
        .context("Roblox Studio is not installed in the local or system Versions directories")
}

fn run_checked(command: &mut Command, label: &str) -> Result<()> {
    command.stdin(Stdio::null());
    let tool = label.split_whitespace().next().unwrap_or(label);
    let output = command.output().with_context(|| {
        format!(
            "Failed to start {label}. {}",
            tool_install_action(if tool == "npm" { "node" } else { tool })
        )
    })?;
    if !output.status.success() {
        let told = [&output.stdout, &output.stderr].map(|bytes| {
            let text = String::from_utf8_lossy(bytes);
            tail_text(plain_text(&text).trim(), 4000)
        });
        bail!(
            "{label} failed ({}):\n{}",
            output.status,
            told.join("\n").trim()
        );
    }
    for bytes in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(bytes);
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            crate::log_global(3, format_args!("{label}: {line}"));
        }
    }
    Ok(())
}

fn find_command(name: &str) -> Option<PathBuf> {
    find_command_in(&env::var_os("PATH")?, name)
}

pub(crate) fn find_command_in(path: &OsStr, name: &str) -> Option<PathBuf> {
    let extensions: &[&str] = if cfg!(windows) {
        &[".exe", ".cmd", ".bat", ""]
    } else {
        &[""]
    };
    for directory in env::split_paths(path) {
        for extension in extensions {
            let candidate = directory.join(format!("{name}{extension}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn tool_install_action(tool: &str) -> String {
    match tool {
        "git" => "Install Git and restart the terminal".to_string(),
        "node" => "Install Node.js when TypeScript is used".to_string(),
        "wally" => "Not needed: `rbx wally` downloads it".to_string(),
        "lune" => "Install lune through Rokit or add it to PATH".to_string(),
        "rbxtsc" => "Install roblox-ts in the project when TypeScript is used".to_string(),
        _ => format!("Install {tool} or add it to PATH"),
    }
}

fn relative_display(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn safe_file_stem(value: &str) -> String {
    let mut output = String::new();
    let mut pending_separator = false;
    for character in value.to_ascii_lowercase().chars() {
        if character.is_ascii_alphanumeric() {
            if pending_separator && !output.is_empty() {
                output.push('-');
            }
            output.push(character);
            pending_separator = false;
        } else {
            pending_separator = !output.is_empty();
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docs_keep_the_renium_topics_and_ask_roblox_for_the_rest() {
        let docs = |topic| docs_topic(topic, |topic| Ok(format!("Roblox: {topic}"))).unwrap();
        assert!(docs("").starts_with("## Guides"));
        assert!(docs("readme").starts_with("# Renium CLI"));
        assert!(docs("RENIUM.md").contains("# Renium for agents"));
        assert!(docs("sync").starts_with("# Sync"));
        let rojo = docs("rojo");
        for told in [
            "| `rojo serve",
            "| `rojo build",
            "| `rojo sourcemap",
            "| `rojo syncback",
            "| `rojo upload",
            "| `rojo init",
            "| `rojo fmt-project",
            "| `rojo plugin install",
            "rokit.toml",
            "aftman.toml",
            "wally install",
            "GitHub Actions",
            "VS Code",
        ] {
            assert!(rojo.contains(told), "{told}");
        }
        let mut wrong = Vec::new();
        for (topic, command, section) in [
            ("live sync", "rbx lon: ", "## Live Sync"),
            ("undo", "rbx rev: ", "## File-backed undo"),
            ("how do I undo a change", "rbx rev: ", "## File-backed undo"),
            ("close studio", "rbx sx: ", "rbx docs roblox close studio"),
            ("logs", "rbx co: ", "rbx docs "),
            ("sc", "rbx sc: ", "## Capture"),
            ("find text in scripts", "rbx sg: ", "rbx docs "),
            ("Replace text in scripts", "rbx se: ", "rbx docs "),
            ("write a new script", "rbx se --new: ", "rbx docs "),
            ("what changed?", "rbx cmp: ", "rbx docs "),
            ("restart play", "rbx play -r: ", "rbx docs "),
            ("add a part", "rbx ba: ", "rbx docs "),
            (
                "preview a closed window",
                "rbx sc --preview: ",
                "## Capture",
            ),
            (
                "make a walk animation",
                "rbx sc --play: ",
                "rbx ba --batch: ",
            ),
            ("import html as ui", "rbx mip: ", "## UI from HTML"),
            ("compare with a design", "rbx sc --like: ", "rbx docs "),
            ("set property", "rbx bs: ", "rbx docs "),
            ("save the place", "rbx save: ", "rbx bep: "),
            ("rbx inp", "rbx inp: ", "rbx docs "),
            ("bs values", "rbx bs: ", "rbx docs "),
            ("sync conflicts", "rbx lon: ", "## Sync conflicts"),
            ("conflicts", "rbx lon: ", "rbx docs "),
            ("run a check again", "rbx do: ", "rbx docs "),
            ("walk to a point", "rbx go: ", "Roblox: walk to"),
            ("go", "rbx go: ", "rbx docs "),
            ("switch device", "rbx dev: ", "rbx docs "),
            ("memory leak", "rbx perf --repeat: ", "## Memory leaks"),
            ("frame rate", "rbx perf: ", "rbx docs "),
            ("wait for something", "rbx wait: ", "Roblox: wait"),
            ("RENIUM/playtest.md", "# Play", "rbx play -r"),
            // Roblox has pages on these too, or on a word they leave open.
            ("wait", "rbx wait: ", "Roblox: wait"),
            ("mouse", "rbx inp: ", "Roblox: mouse"),
            ("click a button", "rbx inp: ", "Roblox: click a button"),
            ("list players", "rbx cs: ", "Roblox: list players"),
            ("import a model", "rbx mip: ", "Roblox: import a model"),
            ("turn a place file into files", "rbx pi: ", "rbx docs "),
            ("git merge conflict", "rbx vcm: ", "rbx docs "),
            (
                "why does studio not connect",
                "rbx status: ",
                "## Studio is busy, frozen or not connected",
            ),
            (
                "save player data",
                "rbx docs best-practices/saves: ",
                "Roblox: save player data",
            ),
            (
                "lag on phones",
                "rbx docs best-practices/performance: ",
                "rbx docs roblox lag",
            ),
            (
                "test with two players",
                "rbx play -p 2: ",
                "## Several players",
            ),
            (
                "what costs most fps",
                "rbx perf scene: milliseconds",
                "## What costs",
            ),
            (
                "switch things off one by one and measure the frame time",
                "rbx perf --variant: ",
                "## Is it faster",
            ),
            (
                "run a script without Studio",
                "rbx test --offline: ",
                "## Tests without Studio",
            ),
            (
                "my listener stops after two minutes",
                "rbx docs runtime listeners",
                "## Listeners",
            ),
            ("playtest kept checks", "", "## Kept checks"),
            (
                "what does updatePerform mean",
                "rbx perf means:\n",
                "::updatePerform: ",
            ),
            ("RenderStepped", "", "Roblox: RenderStepped"),
            ("take turns studio", "rbx turn: ", "## Taking turns"),
            (
                "test an old version of the scripts",
                "rbx play --with: ",
                "## Try other scripts",
            ),
            (
                "see a model from every side",
                "rbx sc --around: ",
                "## Capture a picture",
            ),
            (
                "rejoin and read the save",
                "rbx test --rejoin: ",
                "rbx docs best-practices/saves: ",
            ),
            (
                "seed an old save",
                "rbx play --seed: ",
                "rbx docs best-practices/saves: ",
            ),
            (
                "change many buttons at once",
                "rbx bs --where: ",
                "Roblox: ",
            ),
            ("undo my last push", "rbx rev: ", "## File-backed undo"),
            ("push one script", "rbx ps: ", "rbx docs "),
            ("pull changes from studio", "rbx pl: ", "rbx docs "),
            (
                "compare two versions of a place",
                "rbx cmp: ",
                "data-inspect compare",
            ),
            ("set up a new project", "rbx init: ", ""),
            ("simulate slow internet", "rbx net: ", "rbx docs "),
            ("stop the running test", "rbx play -x: ", "rbx docs "),
            (
                "run a test with a phone",
                "rbx test --device: ",
                "rbx docs ",
            ),
            ("open a published place", "rbx so: ", "rbx docs "),
            ("insert a free model", "rbx ai: ", "rbx docs "),
            ("work with a friend on one project", "rbx collab: ", ""),
            ("move the character", "rbx go: ", "Roblox: "),
            ("find where a function is used", "rbx sg: ", ""),
            ("publish the game", "rbx publish: ", "## Publish a game"),
            ("run code on the server", "rbx l: ", ""),
            ("turn off automatic updates", "rbx upd auto: ", ""),
            ("read a datastore in the test", "rbx play --saves: ", ""),
            // What `rbx oc` does with the published game.
            ("change the game description", "rbx oc place update: ", ""),
            ("download a game", "rbx oc fetch: ", "rbx docs "),
            ("ban a player", "rbx oc restriction ban: ", "## Bans"),
            (
                "restart servers",
                "rbx oc universe migrate: ",
                "## Restart servers",
            ),
            (
                "restart servers after an update",
                "rbx oc universe migrate: ",
                "Roblox: ",
            ),
            (
                "message all servers",
                "rbx oc universe message: ",
                "Roblox: ",
            ),
            (
                "live server logs",
                "rbx oc server logs: ",
                "## Live servers",
            ),
            (
                "what does the game earn",
                "rbx oc analytics metrics: ",
                "## Analytics",
            ),
            ("make a game pass", "rbx oc pass create: ", "Roblox: "),
            (
                "sell a pass in the shop",
                "rbx docs best-practices/ui: ",
                "Roblox: ",
            ),
            (
                "restore an old version of a player's save",
                "rbx oc data revisions: ",
                "Roblox: ",
            ),
            (
                "change a value in a data store",
                "rbx oc data upsert: ",
                "Roblox: ",
            ),
            (
                "which permissions does the key need",
                "rbx oc key: ",
                "Roblox: ",
            ),
        ] {
            let text = docs(topic);
            if !(text.starts_with(command) && text.contains(section)) {
                wrong.push(format!(
                    "{topic}: {}",
                    text.lines().take(5).collect::<Vec<_>>().join(" | ")
                ));
            }
        }
        for (line, ..) in crate::cli::jobs::ONLINE {
            let shown = [
                format!("rbx {line} "),
                format!("`{line}"),
                format!("rbx {line}`"),
            ];
            let mut guides = EMBEDDED_AGENT_GUIDES.iter();
            if !guides.any(|(_, text)| shown.iter().any(|shown| text.contains(shown))) {
                wrong.push(format!("no guide shows rbx {line}"));
            }
        }
        assert_eq!(docs("roblox undo"), "Roblox: undo");
        for topic in [
            "Model",
            "Players",
            "Focus",
            "Humanoid.MoveTo",
            "string.find",
        ] {
            let text = docs(topic);
            if text != format!("Roblox: {topic}") {
                wrong.push(format!("{topic}: {text}"));
            }
        }
        // How a game is made is for Roblox to say; a section of Renium that has
        // all the words is only named.
        for topic in [
            "touch a part to give coins",
            "walk speed",
            "point light",
            "award a badge",
            "kick a player",
            "a private server",
            "tween a part",
            "memory store queue",
        ] {
            let text = docs(topic);
            let named = text.strip_suffix(&format!("Roblox: {topic}"));
            if named.is_none_or(|named| named.lines().count() > 2 || named.contains("\n#")) {
                wrong.push(format!("{topic}: {text}"));
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn init_goes_by_a_rojo_project_in_place() -> Result<()> {
        let root = crate::tests::support::temp_dir("init-rojo-project");
        fs::create_dir_all(root.join("src/client"))?;
        fs::write(
            root.join("default.project.json"),
            serde_json::to_vec(&serde_json::json!({
                "name": "rojo-place",
                "tree": {
                    "$className": "DataModel",
                    "ReplicatedStorage": { "$path": "src/shared" },
                    "StarterPlayer": { "StarterPlayerScripts": { "$path": "src/client" } }
                }
            }))?,
        )?;
        run_init(InitArgs {
            kind: None,
            skip_git: false,
            path: root.clone(),
            with: Vec::new(),
            rojo: None,
            guides: Guides::Auto,
            preview: false,
        })?;
        let project = fs::read_to_string(root.join(PROJECT_FILE_NAME))?;
        let value: serde_json::Value = serde_json::from_str(&project)?;
        assert_eq!(value["schemaVersion"], 1);
        assert_eq!(value["rojoProject"], "default.project.json");
        assert_eq!(value.get("tree"), None);
        assert!(root.join(PROJECT_INSTRUCTIONS_FILE).is_file());
        let project = root.join(PROJECT_FILE_NAME);
        let refreshed = || refresh_outdated_agent_instructions(Some(&project), false);
        assert_eq!(refreshed()?, None);
        fs::remove_dir_all(root.join(PROJECT_GUIDES_DIRECTORY))?;
        let every = format!(
            "updated {} agent guides; reread RENIUM.md before the next Renium step",
            agent_guides()?.len()
        );
        assert_eq!(refreshed()?, Some(every));
        let guides = root.join(PROJECT_INSTRUCTIONS_FILE);
        let newer = "<!-- renium-version: 999.0.0 -->\nof a teammate\n";
        fs::write(&guides, newer)?;
        assert_eq!(refreshed()?, None);
        assert_eq!(fs::read_to_string(&guides)?, newer);
        fs::remove_file(guides)?;
        assert_eq!(
            refresh_outdated_agent_instructions(Some(&project), true)?,
            None
        );
        assert!(!root.join(PROJECT_INSTRUCTIONS_FILE).exists());
        let added = "added the agent guides RENIUM.md and RENIUM/".to_string();
        assert_eq!(refreshed()?, Some(added));
        fs::remove_file(root.join(PROJECT_FILE_NAME))?;
        fs::remove_file(root.join("default.project.json"))?;
        fs::write(root.join(EXPERIENCE_FILE), r#"{"gameId":1,"places":{}}"#)?;
        run_init(InitArgs {
            kind: None,
            skip_git: false,
            path: root.clone(),
            with: Vec::new(),
            rojo: None,
            guides: Guides::Auto,
            preview: false,
        })?;
        assert!(!root.join(PROJECT_FILE_NAME).exists());
        let _ = fs::remove_dir_all(&root);
        Ok(())
    }

    /// A project gets the guides where an agent reads them or its user wants
    /// them, and no command adds them to a project that is Rojo's alone.
    #[test]
    fn a_project_gets_the_guides_only_where_somebody_reads_them() -> Result<()> {
        for (guides, adds) in [
            (Guides::Auto, [false, true]),
            (Guides::Always, [true, true]),
            (Guides::Never, [false, false]),
        ] {
            assert_eq!([false, true].map(|agent| guides.adds(agent)), adds);
        }
        let has_guides = |root: &Path| {
            let files = ["AGENTS.md", "CLAUDE.md", PROJECT_INSTRUCTIONS_FILE];
            let places = files.into_iter().chain([PROJECT_GUIDES_DIRECTORY]);
            places.filter(|name| root.join(name).exists()).count()
        };
        for (guides, count) in [(Guides::Always, 4), (Guides::Never, 0)] {
            let root = crate::tests::support::temp_dir("init-guides");
            run_init(InitArgs {
                kind: None,
                skip_git: false,
                path: root.clone(),
                with: Vec::new(),
                rojo: None,
                guides,
                preview: false,
            })?;
            assert_eq!(has_guides(&root), count, "{guides:?}");
            guide_new_project(&root)?;
            refresh_outdated_agent_instructions(Some(&root.join(PROJECT_FILE_NAME)), false)?;
            assert_eq!(has_guides(&root), count, "{guides:?} later");
        }
        let root = crate::tests::support::temp_dir("rojo-guides");
        let project = root.join("default.project.json");
        fs::write(
            &project,
            r#"{"name": "a", "tree": {"$className": "DataModel"}}"#,
        )?;
        for at in [&project, &root] {
            refresh_outdated_agent_instructions(Some(at), false)?;
        }
        assert_eq!(has_guides(&root), 0);
        Ok(())
    }

    /// roblox-ts refuses to compile without these options and without a Rojo
    /// project that maps its output, Wally without a registry.
    #[test]
    fn a_new_project_has_what_roblox_ts_and_wally_ask_for() -> Result<()> {
        let root = crate::tests::support::temp_dir("init-roblox-ts");
        let args = InitArgs {
            kind: None,
            skip_git: true,
            path: root.clone(),
            with: vec![InitFeature::RobloxTs, InitFeature::Wally],
            rojo: None,
            guides: Guides::Never,
            preview: false,
        };
        let rojo = new_roblox_ts_project(&args, &root, None)?;
        let files = init_files(&root, Path::new("src"), &args, rojo.as_deref())?;
        let files = BTreeMap::from_iter(files);
        let read = |name: &str| {
            let text = files.get(&root.join(name));
            let text = text.with_context(|| format!("{name} is not written"))?;
            Ok::<_, anyhow::Error>(String::from_utf8(text.clone())?)
        };
        let config: Value = serde_json::from_str(&read("tsconfig.json")?)?;
        let asked = json!({
            "allowSyntheticDefaultImports": true,
            "module": "commonjs",
            "moduleDetection": "force",
            "moduleResolution": "Node",
            "noLib": true,
            "outDir": "out",
            "rootDir": "src",
            "strict": true,
            "target": "ESNext",
            "typeRoots": ["node_modules/@rbxts"],
        });
        for (name, value) in asked.as_object().unwrap() {
            assert_eq!(&config["compilerOptions"][name], value, "{name}");
        }
        let package: Value = serde_json::from_str(&read("package.json")?)?;
        assert_eq!(package["scripts"]["build"], "rbxtsc");
        for name in ["@rbxts/compiler-types", "@rbxts/types", "roblox-ts"] {
            assert!(package["devDependencies"][name].is_string(), "{name}");
        }
        assert!(read("default.project.json")?.contains("\"out/"));
        for name in ["server/main.server", "client/main.client", "shared/module"] {
            assert!(
                files.contains_key(&root.join(format!("src/{name}.ts"))),
                "{name}"
            );
        }
        let wally = read("wally.toml")?;
        let registry = "registry = \"https://github.com/UpliftGames/wally-index\"";
        assert!(wally.contains(registry), "{wally}");
        Ok(())
    }

    /// A new roblox-ts project is compiled once its packages are there, so that
    /// what it maps exists, and it stays where that fails.
    #[test]
    fn a_new_roblox_ts_project_is_compiled_first() {
        let name = "project::workflows::tests::a_new_roblox_ts_project_is_compiled_first";
        #[cfg(unix)]
        let bin = crate::tests::support::program_dir("package-manager");
        #[cfg(windows)]
        let bin = crate::tests::support::temp_dir("package-manager");
        let paths = std::env::var_os("PATH").unwrap();
        let paths = std::iter::once(bin.clone()).chain(std::env::split_paths(&paths));
        let paths = std::env::join_paths(paths).unwrap();
        let environment = [("PATH", paths.to_str().unwrap())];
        if !crate::tests::support::runs_alone_with(name, &environment) {
            return;
        }
        let paths = std::env::var_os("PATH").unwrap();
        let bin = std::env::split_paths(&paths).next().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let text = "#!/bin/sh\necho \"$*\" >> \"$(dirname \"$0\")/asked\"\n[ \"$1\" != run ]\n";
            fs::write(bin.join("npm"), text).unwrap();
            fs::set_permissions(bin.join("npm"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(windows)]
        {
            let text = "@echo %*>> \"%~dp0asked\"\r\n@if \"%1\"==\"run\" exit /b 1\r\n";
            fs::write(bin.join("npm.cmd"), text).unwrap();
        }
        let root = crate::tests::support::temp_dir("compiled-first");
        run_init(InitArgs {
            kind: None,
            skip_git: true,
            path: root.clone(),
            with: vec![InitFeature::RobloxTs],
            rojo: None,
            guides: Guides::Never,
            preview: false,
        })
        .unwrap();
        let asked = fs::read_to_string(bin.join("asked")).unwrap();
        let asked = asked.lines().map(str::trim).collect::<Vec<_>>();
        assert_eq!(asked.len(), 2, "{asked:?}");
        assert!(asked[0].contains("install"), "{asked:?}");
        assert_eq!(asked[1], "run build");
        assert!(root.join("default.project.json").is_file());
    }

    #[test]
    fn a_game_made_from_nothing_starts_as_a_new_place() {
        let root = crate::tests::support::temp_dir("new-place");
        crate::daemon::TEST_DAEMON.set(Some(|_, _| panic!("a new place asks no Studio")));
        let init = || {
            run_init(InitArgs {
                kind: None,
                skip_git: false,
                path: root.clone(),
                with: vec![InitFeature::Baseplate],
                rojo: None,
                guides: Guides::Auto,
                preview: false,
            })
        };
        init().unwrap();
        for (service, names) in [
            ("Workspace", &["Baseplate", "SpawnLocation"][..]),
            ("Lighting", &["Sky", "Atmosphere"]),
            ("TextChatService", &[]),
        ] {
            let store = root.join(format!("instances/{service}.renium"));
            let document = crate::settings::bytecode::SettingsBytecode::read_file(&store).unwrap();
            for name in names {
                let mut instances = document.instances.iter();
                assert!(instances.any(|instance| instance.name == *name), "{name}");
            }
            // Studio gives a new place this one, which nobody changed then.
            let mut instances = document.instances.iter();
            let style = instances.any(|instance| instance.properties.contains_key("LightingStyle"));
            assert_eq!(style, service == "Lighting");
        }
        assert!(init().unwrap_err().to_string().contains("already"));
        crate::daemon::TEST_DAEMON.set(None);
    }

    #[test]
    fn init_says_what_it_brings_up_to_date_and_leaves_the_rest() {
        let root = crate::tests::support::temp_dir("init-again");
        let init = |preview: bool, with: Vec<InitFeature>| {
            run_init(InitArgs {
                kind: None,
                skip_git: false,
                path: root.clone(),
                with,
                rojo: None,
                guides: Guides::Auto,
                preview,
            })
        };
        init(false, Vec::new()).unwrap();
        let (project, claude) = (root.join(PROJECT_FILE_NAME), root.join("CLAUDE.md"));
        let guide = root.join(PROJECT_INSTRUCTIONS_FILE);
        let (own, rules, old) = (r#"{"schemaVersion":1}"#, "# Rules\n", "# Renium 0.1\n");
        let text = |path: &Path| fs::read_to_string(path).unwrap();
        let current = text(&guide);
        fs::write(&project, own).unwrap();
        fs::write(&claude, rules).unwrap();
        fs::write(&guide, old).unwrap();

        let plan = crate::app::output::capture_json_output(|| init(true, Vec::new())).unwrap();
        let listed = |list: &str, names: [&str; 2]| {
            let list = plan[list].as_array().unwrap();
            names.iter().all(|name| list.contains(&json!(name)))
        };
        assert!(
            listed("update", ["CLAUDE.md", PROJECT_INSTRUCTIONS_FILE]),
            "{plan}"
        );
        assert_eq!(plan["update"].as_array().unwrap().len(), 2, "{plan}");
        assert_eq!(plan["create"], json!([]));
        assert!(listed("keep", ["AGENTS.md", PROJECT_FILE_NAME]), "{plan}");
        let as_before = || {
            assert_eq!(
                [text(&claude), text(&project), text(&guide)],
                [rules, own, old]
            )
        };
        as_before();

        // What a failed one changed is as it was before.
        fs::write(root.join(".git"), "gitdir: nowhere\n").unwrap();
        init(false, vec![InitFeature::Git]).unwrap_err();
        as_before();
        fs::remove_file(root.join(".git")).unwrap();
        init(false, Vec::new()).unwrap();
        assert_eq!(text(&claude), format!("{rules}\n{CLAUDE_POINTER}"));
        assert_eq!([text(&project), text(&guide)], [own, &current]);
    }

    #[test]
    fn the_guide_of_a_project_ends_with_the_revision_it_is_of() {
        let marked = format!(
            "{}\n<!-- renium-instructions: {} -->\n",
            EMBEDDED_AGENT_INSTRUCTIONS.trim_end_matches('\n'),
            env!("RENIUM_INSTRUCTIONS_REVISION")
        );
        assert_eq!(agent_instructions().unwrap(), marked.as_bytes());
    }

    #[test]
    fn init_keeps_one_pointer_to_the_renium_guide() {
        let root = crate::tests::support::temp_dir("agent-instructions");
        let agents = root.join("AGENTS.md");
        let claude = root.join("CLAUDE.md");
        fs::write(&agents, "# Old guide\n\nrenium-0.1.4\n").unwrap();
        fs::write(&claude, "Read and follow AgEnTs.Md.\n").unwrap();

        run_init(InitArgs {
            kind: None,
            skip_git: false,
            path: root.clone(),
            with: Vec::new(),
            rojo: None,
            guides: Guides::Auto,
            preview: false,
        })
        .unwrap();
        assert_eq!(fs::read_to_string(&agents).unwrap(), AGENT_POINTER);
        assert_eq!(
            fs::read_to_string(&claude).unwrap(),
            "Read and follow AgEnTs.Md.\n"
        );
        fs::write(&claude, format!("# Rules\n\n{AGENT_POINTER}")).unwrap();
        assert_eq!(
            String::from_utf8(merged_instruction_file(&claude).unwrap()).unwrap(),
            format!("# Rules\n\n{CLAUDE_POINTER}"),
            "the read-me pointer becomes the import"
        );
        assert!(claude_pointer_outdated(&root));
        fs::write(&claude, CLAUDE_POINTER).unwrap();
        assert!(!claude_pointer_outdated(&root));
        assert_eq!(
            merged_instruction_file(&claude).unwrap(),
            CLAUDE_POINTER.as_bytes()
        );
        fs::remove_file(&claude).unwrap();
        assert_eq!(
            merged_instruction_file(&claude).unwrap(),
            CLAUDE_POINTER.as_bytes()
        );
        assert_eq!(
            merged_instruction_file(&root.join("missing-AGENTS.md")).unwrap(),
            AGENT_POINTER.as_bytes()
        );
        assert_eq!(
            fs::read(root.join(PROJECT_INSTRUCTIONS_FILE)).unwrap(),
            agent_instructions().unwrap()
        );
        let guides = agent_guides().unwrap();
        assert!(!guides.is_empty());
        for (name, content) in &guides {
            assert_eq!(
                fs::read(root.join(PROJECT_GUIDES_DIRECTORY).join(name)).unwrap(),
                *content
            );
        }

        fs::write(
            root.join(PROJECT_INSTRUCTIONS_FILE),
            [agent_instructions().unwrap(), b"\nchanged\n".to_vec()].concat(),
        )
        .unwrap();
        fs::write(
            root.join(PROJECT_GUIDES_DIRECTORY).join(&guides[0].0),
            "outdated",
        )
        .unwrap();
        let removed = ["removed.md", "best-practices/removed.md"]
            .map(|name| root.join(PROJECT_GUIDES_DIRECTORY).join(name));
        for path in &removed {
            fs::write(path, "old guide").unwrap();
        }
        let refreshed = || {
            refresh_outdated_agent_instructions(Some(&root.join(PROJECT_FILE_NAME)), true).unwrap()
        };
        assert_eq!(
            refreshed().unwrap(),
            format!(
                "updated RENIUM.md, RENIUM/{}; reread before the next Renium step",
                guides[0].0.display()
            )
        );
        assert_eq!(
            fs::read(root.join(PROJECT_INSTRUCTIONS_FILE)).unwrap(),
            agent_instructions().unwrap()
        );
        for (name, content) in &guides {
            assert_eq!(
                fs::read(root.join(PROJECT_GUIDES_DIRECTORY).join(name)).unwrap(),
                *content
            );
        }
        assert!(!removed.iter().any(|path| path.exists()));
        assert_eq!(refreshed(), None);
        let crlf = String::from_utf8(agent_instructions().unwrap())
            .unwrap()
            .replace('\n', "\r\n");
        fs::write(root.join(PROJECT_INSTRUCTIONS_FILE), &crlf).unwrap();
        let guide = root.join(PROJECT_GUIDES_DIRECTORY).join(&guides[0].0);
        let text = String::from_utf8(guides[0].1.clone()).unwrap();
        fs::write(&guide, text.replace('\n', "\r\n")).unwrap();
        assert_eq!(refreshed(), None);
        assert_eq!(
            fs::read_to_string(root.join(PROJECT_INSTRUCTIONS_FILE)).unwrap(),
            crlf
        );

        fs::write(&agents, "# Project rules\n\nKeep this.\n").unwrap();
        fs::write(&claude, "# Claude rules\n").unwrap();
        run_init(InitArgs {
            kind: None,
            skip_git: false,
            path: root.clone(),
            with: Vec::new(),
            rojo: None,
            guides: Guides::Auto,
            preview: false,
        })
        .unwrap();
        assert_eq!(
            fs::read_to_string(&agents).unwrap(),
            format!("# Project rules\n\nKeep this.\n\n{AGENT_POINTER}")
        );
        assert_eq!(
            fs::read_to_string(&claude).unwrap(),
            format!("# Claude rules\n\n{CLAUDE_POINTER}")
        );
        let before = [fs::read(&agents).unwrap(), fs::read(&claude).unwrap()];
        run_init(InitArgs {
            kind: None,
            skip_git: false,
            path: root.clone(),
            with: Vec::new(),
            rojo: None,
            guides: Guides::Auto,
            preview: false,
        })
        .unwrap();
        assert_eq!(
            [fs::read(&agents).unwrap(), fs::read(&claude).unwrap()],
            before
        );
    }

    #[test]
    fn the_guide_ends_with_its_revision() {
        let written = String::from_utf8(agent_instructions().unwrap()).unwrap();
        let revision = env!("RENIUM_INSTRUCTIONS_REVISION");
        let text = EMBEDDED_AGENT_INSTRUCTIONS.trim_end();
        assert_eq!(
            written,
            format!("{text}\n<!-- renium-instructions: {revision} -->\n")
        );
    }

    #[test]
    fn a_guide_refresh_that_breaks_off_is_not_taken_for_a_finished_one() {
        let root = crate::tests::support::temp_dir("agent-instructions-break");
        let instructions = root.join(PROJECT_INSTRUCTIONS_FILE);
        let (name, content) = agent_guides().unwrap().remove(0);
        let guide = root.join(PROJECT_GUIDES_DIRECTORY).join(name);
        fs::create_dir_all(&guide).unwrap();
        fs::write(&instructions, "old").unwrap();
        refresh_agent_instructions(&root).unwrap_err();
        assert_eq!(fs::read_to_string(&instructions).unwrap(), "old");
        fs::remove_dir(&guide).unwrap();
        refresh_agent_instructions(&root).unwrap();
        assert_eq!(fs::read(&guide).unwrap(), content);
    }

    #[test]
    fn a_guide_import_without_the_project_map_gains_it() {
        let root = crate::tests::support::temp_dir("agent-instructions-map");
        let claude = root.join("CLAUDE.md");
        fs::write(
            &claude,
            format!("# Rules\n\n{}\n", claude_pointer_without_map()),
        )
        .unwrap();
        assert!(claude_pointer_outdated(&root));
        assert_eq!(
            String::from_utf8(merged_instruction_file(&claude).unwrap()).unwrap(),
            format!("# Rules\n\n{CLAUDE_POINTER}")
        );
        fs::write(&claude, CLAUDE_POINTER).unwrap();
        assert!(!claude_pointer_outdated(&root));

        let windows = |text: &str| text.replace('\n', "\r\n");
        fs::write(
            &claude,
            windows(&format!("# Rules\n\n{}\n", claude_pointer_without_map())),
        )
        .unwrap();
        assert!(claude_pointer_outdated(&root));
        let upgraded = windows(&format!("# Rules\n\n{CLAUDE_POINTER}"));
        assert_eq!(
            String::from_utf8(merged_instruction_file(&claude).unwrap()).unwrap(),
            upgraded,
            "a CRLF file keeps its line endings and gets no second import"
        );
        fs::write(&claude, &upgraded).unwrap();
        assert!(!claude_pointer_outdated(&root));
        assert_eq!(
            String::from_utf8(merged_instruction_file(&claude).unwrap()).unwrap(),
            upgraded
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_project_begun_outside_a_repository_gets_one() -> Result<()> {
        let root = crate::tests::support::temp_dir("init-kind-git");
        let begin = |path: &Path, skip_git: bool| {
            run_init(InitArgs {
                kind: Some(RojoKind::Model),
                skip_git,
                path: path.to_path_buf(),
                with: Vec::new(),
                rojo: None,
                guides: Guides::Never,
                preview: false,
            })?;
            let set_up = [".git", ".gitattributes"];
            anyhow::Ok(set_up.map(|name| path.join(name).exists()))
        };
        assert_eq!(begin(&root.join("none"), true)?, [false, false]);
        let outer = root.join("game");
        assert_eq!(begin(&outer, false)?, [true, true]);
        assert_eq!(begin(&outer.join("tools/inner"), false)?, [false, false]);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_launch_waits_until_closed_test_windows_are_gone() {
        let studio = crate::tests::support::NamedProgram::start("RobloxStudio");
        let pid = studio.id();
        let (waited, gone) = std::sync::mpsc::channel();
        thread::spawn(move || {
            wait_for_studio_processes_to_exit(&[pid]);
            waited.send(())
        });
        assert!(gone.recv_timeout(Duration::from_millis(500)).is_err());
        drop(studio);
        gone.recv_timeout(Duration::from_secs(8)).unwrap();
    }

    #[test]
    fn a_lock_file_decides_which_package_manager_installs() {
        let root = crate::tests::support::temp_dir("package-manager");
        for (lock, name) in [
            ("pnpm-lock.yaml", "pnpm"),
            ("yarn.lock", "yarn"),
            ("bun.lock", "bun"),
            ("bun.lockb", "bun"),
            ("package-lock.json", "npm"),
        ] {
            fs::write(root.join(lock), "").unwrap();
            let chosen = match project_package_manager(&root) {
                Ok(path) => path.file_stem().unwrap().to_string_lossy().into_owned(),
                Err(missing) => missing.to_string(),
            };
            assert!(
                chosen == name || chosen.starts_with(&format!("{name} is selected")),
                "{lock}: {chosen}"
            );
            fs::remove_file(root.join(lock)).unwrap();
        }
    }

    #[test]
    fn roblox_ts_is_installed_only_where_the_project_asks_for_it() {
        let root = crate::tests::support::temp_dir("roblox-ts-asked");
        let asked = |package: &str, config: &str| {
            fs::write(root.join("package.json"), package).unwrap();
            fs::write(root.join("tsconfig.json"), config).unwrap();
            validate_roblox_ts_project(&root).map_err(|error| error.to_string())
        };
        let uses = r#"{"devDependencies":{"roblox-ts":"^3"}}"#;
        assert_eq!(asked(uses, "{}"), Ok(()));
        let unused = asked("{}", "{}").unwrap_err();
        assert!(unused.contains("must declare roblox-ts"), "{unused}");
        for config in ["[]", "no"] {
            let wrong = asked(uses, config).unwrap_err();
            assert!(wrong.contains("tsconfig.json"), "{wrong}");
        }
    }

    #[test]
    fn another_build_of_rbx_on_the_path_is_told() {
        let root = crate::tests::support::temp_dir("stale-rbx");
        let folders = ["own", "same", "old", "foreign", "none"].map(|name| root.join(name));
        for (folder, text) in folders.iter().zip([
            "RENIUM_AGENT_CLI new",
            "RENIUM_AGENT_CLI new",
            "RENIUM_AGENT_CLI old",
            "another program",
        ]) {
            fs::create_dir(folder).unwrap();
            fs::write(folder.join("rbx.exe"), text).unwrap();
        }
        let old = folders[2].join("rbx.exe");
        let path = [&folders[..], &folders[2..3]].concat();
        let stale = stale_rbx_copies(path, &folders[0].join("rbx.exe"));
        assert_eq!(stale, std::slice::from_ref(&old));
        let told = rbx_launcher_check(&stale);
        assert_eq!(told.status, "warn");
        assert!(told.detail.contains(&old.display().to_string()));
        assert_eq!(rbx_launcher_check(&[]).status, "ok");
    }

    #[test]
    fn a_project_made_with_git_merges_its_stores() -> Result<()> {
        let root = crate::tests::support::temp_dir("init-with-git");
        let _clean = crate::system::files::OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        run_init(InitArgs {
            kind: None,
            skip_git: false,
            path: root.clone(),
            with: vec![InitFeature::Git],
            rojo: None,
            guides: Guides::Auto,
            preview: false,
        })?;
        let attributes = fs::read_to_string(root.join(".gitattributes"))?;
        assert!(attributes.contains("merge=renium"), "{attributes}");
        let config = fs::read_to_string(root.join(".git/config"))?;
        // Git puts the path in quotes itself.
        assert!(config.contains("--path %P\n"), "{config}");
        Ok(())
    }

    #[test]
    fn a_project_begun_in_a_repository_shows_its_stores_there() -> Result<()> {
        let root = crate::tests::support::temp_dir("init-in-git");
        crate::system::tools::run_git_checked("git", &["init".to_string()], &root)?;
        let own = "* text=auto\n*.rbxm binary";
        fs::write(root.join(".gitattributes"), own)?;
        let project = root.join("game");
        let begin = || {
            run_init(InitArgs {
                kind: None,
                skip_git: false,
                path: project.clone(),
                with: Vec::new(),
                rojo: None,
                guides: Guides::Auto,
                preview: false,
            })
        };
        begin()?;
        begin()?;
        let written = fs::read_to_string(project.join(".gitattributes"))?;
        assert_eq!(
            written,
            format!(
                "{}\n{}\n",
                git_filter::ATTRIBUTES[0],
                git_filter::ATTRIBUTES[1]
            )
        );
        assert_eq!(fs::read_to_string(root.join(".gitattributes"))?, own);
        let ignored = project.join(".gitignore");
        assert_eq!(fs::read_to_string(&ignored)?, "sourcemap.json\n");
        // A Rojo project has its own say about its sourcemap.
        fs::remove_file(&ignored)?;
        let rojo = r#"{"name": "a", "tree": {"$className": "DataModel"}}"#;
        fs::write(project.join("default.project.json"), rojo)?;
        begin()?;
        assert!(!ignored.exists());
        let config = fs::read_to_string(root.join(".git/config"))?;
        assert!(config.contains("[filter \"renium\"]"), "{config}");
        // What a team says of its stores already stays.
        for said in ["*.renium binary diff=renium", "instances/** filter=lfs"] {
            fs::write(project.join(".gitattributes"), said)?;
            begin()?;
            let kept = fs::read_to_string(project.join(".gitattributes"))?;
            assert_eq!(kept, said);
        }
        Ok(())
    }
}
