use std::path::PathBuf;

use clap::Parser;

#[derive(Parser)]
#[command(
    about = "Provision a Renium project for git/GitHub: ignore + attributes policy files and a repo-local diff textconv / merge driver for the binary .renium stores"
)]
pub(crate) struct VcInitArgs {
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
        help = "Only write the policy files; skip `git init`, git config, and remotes",
        long
    )]
    pub(crate) skip_git: bool,
    #[arg(
        help = "Set the `origin` remote to this URL (added or updated)",
        long,
        value_name = "URL"
    )]
    pub(crate) remote: Option<String>,
    #[arg(
        help = "Also write a GitHub workflow that tells on each pull request what it changes in the game",
        long
    )]
    pub(crate) github: bool,
    #[arg(
        help = "Git executable",
        long,
        value_name = "COMMAND",
        default_value = "git"
    )]
    pub(crate) git_path: String,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(crate) pretty: bool,
}

#[derive(Parser)]
#[command(
    about = "Render a binary .renium settings store or package as deterministic text. Wired up by `vc-init` as a git textconv so `git diff` shows real changes"
)]
pub(crate) struct VcTextconvArgs {
    #[arg(help = "The .renium file to render")]
    pub(crate) file: PathBuf,
}

#[derive(Parser)]
#[command(
    about = "Inspect a Renium store, Roblox model or place as text or a structured JSON tree"
)]
pub(crate) struct ViewArgs {
    #[arg(help = "The .renium, .rbxm, .rbxmx, .rbxl or .rbxlx file to inspect")]
    pub(crate) file: PathBuf,
    #[arg(
        help = "Print only the instance at this path and what is inside it, such as Workspace.Map"
    )]
    pub(crate) path: Option<String>,
    #[arg(
        help = "Print every instance; without it a file of more than 200 gives an outline with counts",
        long
    )]
    pub(crate) all: bool,
    #[arg(
        help = "Emit a nested JSON tree (name/class/id/properties/attributes/source) of the file or of the path instead of the human-readable text rendering",
        long
    )]
    pub(crate) json: bool,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(crate) pretty: bool,
}

#[derive(Parser)]
#[command(
    about = "Three-way merge of .renium settings stores at the instance/property level, using stable settings ids as identity. Wired up by `vc-init` as the git merge driver for *.renium; also usable standalone with --output"
)]
pub(crate) struct VcMergeArgs {
    #[arg(
        help = "Common ancestor version (%O in the git merge driver)",
        required_unless_present = "staged"
    )]
    pub(crate) base: Option<PathBuf>,
    #[arg(
        help = "Our version (%A); receives the merge result in driver mode",
        required_unless_present = "staged"
    )]
    pub(crate) ours: Option<PathBuf>,
    #[arg(help = "Their version (%B)", required_unless_present = "staged")]
    pub(crate) theirs: Option<PathBuf>,
    #[arg(
        help = "Merge again the three versions git holds for this conflicted .renium file and write the result to it",
        long,
        value_name = "FILE",
        conflicts_with_all = ["base", "ours", "theirs", "output"]
    )]
    pub(crate) staged: Option<PathBuf>,
    #[arg(
        help = "Repo-relative path of the file being merged (%P), for messages",
        long
    )]
    pub(crate) path: Option<String>,
    #[arg(
        help = "Write the merged store here instead of overwriting OURS",
        short,
        long,
        value_name = "PATH"
    )]
    pub(crate) output: Option<PathBuf>,
    #[arg(
        help = "Resolve conflicting edits by taking this side instead of failing",
        long,
        value_name = "ours|theirs"
    )]
    pub(crate) prefer: Option<String>,
    #[arg(
        help = "Take this side for one conflict, by the id it was listed with (repeatable)",
        long,
        value_name = "ID=ours|theirs"
    )]
    pub(crate) resolve: Vec<String>,
    #[arg(help = "Pretty-print the JSON result", long)]
    pub(crate) pretty: bool,
}

#[derive(Parser)]
pub(crate) struct GenerateSourcemapArgs {
    #[arg(
        help = "Project root directory",
        long,
        value_name = "PATH",
        default_value = "."
    )]
    pub(crate) project_root: PathBuf,
    #[arg(help = "Use this renium.project.jsonc", long)]
    pub(crate) project: Option<PathBuf>,
    #[arg(help = "Sourcemap path to write", short, long, value_name = "PATH")]
    pub(crate) output: Option<PathBuf>,
    #[arg(help = "Print instead of writing", long)]
    pub(crate) stdout: bool,
    #[arg(help = "Read the cached sourcemap", long, requires = "stdout")]
    pub(crate) cached: bool,
    #[arg(help = "Rebuild on file changes", long)]
    pub(crate) watch: bool,
    #[arg(help = "Rebuild interval while watching", long, default_value_t = 250)]
    pub(crate) interval_ms: u64,
    #[arg(help = "Write absolute paths", long)]
    pub(crate) absolute_paths: bool,
    #[arg(
        help = "Only entries matching GLOB (repeatable)",
        long = "filter",
        value_name = "GLOB"
    )]
    pub(crate) filters: Vec<String>,
}

#[derive(Parser)]
pub(crate) struct CursorPollArgs {
    #[arg(help = "Poll interval", long, default_value_t = 16)]
    pub(crate) interval_ms: u64,
}
