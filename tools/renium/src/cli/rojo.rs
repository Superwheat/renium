//! Rojo's own command lines. A project's scripts, tasks, editor extension and
//! tool manager call `rojo`, and where that name leads to Renium they get what
//! Rojo gives them.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};
use serde_json::{Value, json};

use super::{BridgeConnectionArgs, Commands};
use crate::automation::commands::daemon_result;
use crate::automation::op;
use crate::cloud;
use crate::project::config::{self, LoadedProject};
use crate::project::workflows::{BuildArgs, build_once};
use crate::system::files::{OnDrop, create_unique_directory};

#[derive(Args)]
pub(crate) struct RojoServeArgs {
    #[arg(
        help = "Project file, or the folder it is in (default: this folder)",
        value_name = "PROJECT"
    )]
    pub(crate) project: Option<PathBuf>,
    #[arg(long, hide = true)]
    address: Option<String>,
    #[arg(long, hide = true)]
    port: Option<u16>,
    #[arg(long, hide = true, value_delimiter = ',')]
    allowed_hosts: Vec<String>,
}

#[derive(Args)]
pub(crate) struct RojoSourcemapArgs {
    #[arg(
        help = "Project file, or the folder it is in (default: this folder)",
        value_name = "PROJECT"
    )]
    pub(crate) project: Option<PathBuf>,
    #[arg(
        help = "Sourcemap to write (default: print it)",
        short,
        long,
        value_name = "PATH"
    )]
    pub(crate) output: Option<PathBuf>,
    #[arg(help = "Also list what is no script and holds none", long)]
    pub(crate) include_non_scripts: bool,
    #[arg(help = "Write it again after every change of the files", long)]
    pub(crate) watch: bool,
    #[arg(help = "Write absolute paths", long)]
    pub(crate) absolute: bool,
}

#[derive(Args)]
pub(crate) struct RojoUploadArgs {
    #[arg(
        help = "Project file, or the folder it is in (default: this folder)",
        value_name = "PROJECT"
    )]
    pub(crate) project: Option<PathBuf>,
    #[arg(
        help = "Place or model to replace",
        long,
        alias = "asset_id",
        value_name = "ID",
        value_parser = clap::value_parser!(i64).range(1..)
    )]
    asset_id: i64,
    #[arg(
        help = "Open Cloud key (default: ROBLOX_API_KEY, or the key `rbx oc key` stored)",
        long,
        alias = "api_key",
        value_name = "KEY"
    )]
    api_key: Option<String>,
    #[arg(
        help = "Universe of the place (default: Roblox tells it)",
        long,
        alias = "universe_id",
        value_name = "ID",
        value_parser = clap::value_parser!(i64).range(1..)
    )]
    universe_id: Option<i64>,
    #[arg(
        help = "Save a version of the place without publishing it",
        long,
        alias = "skip_publish"
    )]
    skip_publish: bool,
    #[arg(
        help = "Login cookie to upload with instead of a key",
        long,
        value_name = "COOKIE"
    )]
    cookie: Option<String>,
}

#[derive(Args)]
pub(crate) struct RojoSyncbackArgs {
    #[arg(
        help = "Project file, or the folder it is in (default: this folder)",
        value_name = "PROJECT"
    )]
    pub(crate) project: Option<PathBuf>,
    #[arg(
        help = "Place file to take over (.rbxl or .rbxlx)",
        short,
        long,
        value_name = "PLACE"
    )]
    input: PathBuf,
    #[arg(help = "List what changes", short, long)]
    list: bool,
    #[arg(help = "Write nothing", long)]
    dry_run: bool,
    #[arg(short = 'y', long, hide = true)]
    non_interactive: bool,
}

/// Takes the project that a command names as Rojo's do.
pub(crate) fn take_project(command: &mut Commands) -> Option<PathBuf> {
    match command {
        Commands::Build(args) => args.take_source(),
        Commands::RojoServe(args) => args.project.take(),
        Commands::RojoSourcemap(args) => args.project.take(),
        Commands::RojoSyncback(args) => args.project.take(),
        Commands::RojoUpload(args) => args.project.take(),
        _ => None,
    }
}

/// The project a command names: a Rojo project that the Renium project beside
/// it goes by stands for that one, with all that Renium keeps of it.
pub(crate) fn named_project(project: &Path) -> Result<PathBuf> {
    if !project.is_file() {
        return Ok(project.to_path_buf());
    }
    let folder = match project.parent() {
        Some(folder) if !folder.as_os_str().is_empty() => folder,
        _ => Path::new("."),
    };
    if let Some(own) = config::renium_project_file(folder)?
        && let Ok(loaded) = config::load_project(Some(&own), None)
        && loaded.tree_file().file_name() == project.file_name()
    {
        return Ok(own);
    }
    Ok(project.to_path_buf())
}

/// The name Rojo gives the project: its own, else that of its folder.
pub(crate) fn project_name(loaded: &LoadedProject) -> String {
    let folder = || Some(loaded.root.file_name()?.to_string_lossy().into_owned());
    let name = loaded.project.name.clone().or_else(folder);
    name.unwrap_or_else(|| "game".to_string())
}

const LOOK_AGAIN: Duration = Duration::from_secs(1);
/// How long to rest at most after a Live Sync that ended soon after its start.
const REST_AT_MOST: Duration = Duration::from_secs(8);

/// Runs Live Sync for as long as this command does.
pub(crate) fn serve(args: RojoServeArgs, project: Option<&Path>) -> Result<()> {
    let RojoServeArgs {
        project: _,
        address: _,
        port: _,
        allowed_hosts: _,
    } = args;
    let loaded = config::load_project(project, None)?;
    println!(
        "Renium keeps '{}' and Studio in sync, both ways, until you stop this with Ctrl+C.\nIts plugin connects by itself, there is no port to enter.",
        project_name(&loaded)
    );
    let bridge = BridgeConnectionArgs::local(0.5);
    let ask = |operation, parameters| {
        daemon_result(
            operation,
            Some(&loaded.path),
            parameters,
            false,
            Some(&bridge),
        )
    };
    let own = if called_as_rojo() { "rojo" } else { "rbx" };
    let (mut told, mut started) = (String::new(), false);
    // Two waits for the same thing differ in their seconds and in how far
    // Studio is, which comes last.
    let words = |text: &str| {
        let text = text.split(". ").take(2).collect::<String>();
        text.replace(|letter: char| letter.is_ascii_digit(), "")
    };
    let mut tell = |now: String| {
        if words(&now) != told {
            println!("{now}");
            told = words(&now);
        }
    };
    let (mut rest, mut steady, mut since) = (Duration::ZERO, 0, Instant::now());
    loop {
        let by = started.then(std::process::id);
        let running = ask(
            op::LIVE_STATUS,
            json!({ "manageFiles": true, "filesOnly": true, "compact": true, "servedBy": by }),
        );
        let is_on = |status: &Value| status.pointer("/daemon/running") == Some(&json!(true));
        tell(match running {
            Ok(status) if is_on(&status) => {
                steady += 1;
                if steady > 5 {
                    rest = Duration::ZERO;
                }
                said(&status, own)
            }
            Ok(_) if started && !crate::automation::live::is_wanted(&loaded.root) => {
                format!("Live Sync was turned off. `{own} lon` or starting this again turns it on")
            }
            Ok(_) if since.elapsed() < rest => {
                thread::sleep(LOOK_AGAIN);
                continue;
            }
            // It ends with its Studio, with the daemon and when the project
            // file changes, and goes on with what is there then.
            Ok(_) => {
                steady = 0;
                let start = json!({
                    "manageFiles": true,
                    "reset": true,
                    "replaceServices": true,
                    "compact": true,
                    "servedBy": std::process::id(),
                });
                match ask(op::LIVE_START, start) {
                    Ok(status) => {
                        started = true;
                        since = Instant::now();
                        rest = REST_AT_MOST.min(LOOK_AGAIN + rest * 2);
                        said(&status, own)
                    }
                    Err(error) => format!("Waiting for Studio: {error:#}"),
                }
            }
            Err(error) => format!("Waiting for Studio: {error:#}"),
        });
        thread::sleep(LOOK_AGAIN);
    }
}

/// What a Live Sync status means for somebody who looks at it.
fn said(status: &Value, own: &str) -> String {
    let conflicts = status
        .pointer("/daemon/conflicts")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if conflicts > 0 {
        return format!(
            "Studio and the files changed the same thing ({conflicts}). `{own} lst` shows it, `{own} lon --prefer editor` keeps the files, `{own} lon --prefer studio` keeps Studio"
        );
    }
    let error = ["/daemon/error", "/error"]
        .iter()
        .find_map(|at| status.pointer(at).and_then(Value::as_str));
    match error {
        Some(error) => format!("Live Sync: {error}"),
        None => "Connected to Studio".to_string(),
    }
}

/// Builds the project and replaces a place or model on Roblox with it.
pub(crate) fn upload(args: RojoUploadArgs, project: Option<&Path>) -> Result<()> {
    if let Some(cookie) = &args.cookie {
        if args.api_key.is_none() {
            return upload_with_cookie(&args, cookie, project);
        }
        eprintln!("--api-key is given, so --cookie is not used");
    }
    let before = std::env::var_os(cloud::DEFAULT_KEY_ENV);
    // The next command of this process has the key it had.
    let _key = OnDrop::new(|| crate::restore_env_var(cloud::DEFAULT_KEY_ENV, before.as_deref()));
    if let Some(key) = &args.api_key {
        crate::restore_env_var(cloud::DEFAULT_KEY_ENV, Some(key.as_ref()));
    }
    let loaded = config::load_project(project, None)?;
    if loaded.project.build_target.is_some() {
        return upload_model(&loaded, args.asset_id);
    }
    let universe = match args.universe_id {
        Some(universe) => universe,
        None => crate::automation::lookup_universe_for_place(args.asset_id)
            .context("Roblox did not tell the universe of the place; pass --universe-id ID")?,
    };
    let (universe, place) = (universe.to_string(), args.asset_id.to_string());
    let mut line = vec!["publish", "--open-cloud", "--universe", &universe];
    line.extend(["--place-id", &place]);
    line.extend(args.skip_publish.then_some("--saved"));
    run_line(&line, Some(&loaded.path))
}

/// Runs a command line of Renium's own.
pub(crate) fn run_line(line: &[&str], project: Option<&Path>) -> Result<()> {
    let line = line.iter().map(ToString::to_string).collect::<Vec<_>>();
    super::dispatch::dispatch(super::queue::read(&line)?, project)
}

fn upload_with_cookie(args: &RojoUploadArgs, cookie: &str, project: Option<&Path>) -> Result<()> {
    if args.skip_publish {
        bail!("--skip-publish needs --api-key KEY: an upload with a cookie always publishes");
    }
    if args.universe_id.is_some() {
        eprintln!("--universe-id is not used with --cookie");
    }
    let loaded = config::load_project(project, None)?;
    with_built(&loaded, |file| {
        send_with_cookie(COOKIE_UPLOADS, args.asset_id, cookie, &std::fs::read(file)?)
    })?;
    crate::emit_global_output(
        &json!({ "ok": true, "assetId": args.asset_id, "done": true }),
        &format!(
            "Uploaded the project as a new version of asset {}",
            args.asset_id
        ),
    )
}

const COOKIE_UPLOADS: &str = "https://data.roblox.com/Data/Upload.ashx";

fn send_with_cookie(address: &str, asset: i64, cookie: &str, file: &[u8]) -> Result<()> {
    // Another address, which an answer may lead to, must not get the cookie.
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(120))
        .timeout_write(Duration::from_secs(120))
        .build();
    let send = |token: Option<&str>| {
        let request = (agent.post(address))
            .query("assetid", &asset.to_string())
            .set("Cookie", &format!(".ROBLOSECURITY={cookie}"))
            .set("User-Agent", "Roblox/WinInet")
            .set("Content-Type", "application/xml")
            .set("Accept", "application/json");
        let request = match token {
            Some(token) => request.set("X-CSRF-Token", token),
            None => request,
        };
        match request.send_bytes(file) {
            Ok(answer) | Err(ureq::Error::Status(_, answer)) => Ok(answer),
            Err(error) => Err(error).context("The upload did not reach Roblox"),
        }
    };
    let mut answer = send(None)?;
    let token = answer.header("X-CSRF-Token").map(str::to_string);
    if let Some(token) = token.filter(|_| answer.status() == 403) {
        answer = send(Some(&token))?;
    }
    let status = answer.status();
    if (200..300).contains(&status) {
        return Ok(());
    }
    let said = answer.into_string().unwrap_or_default();
    let hint = match status {
        401 | 403 => ". The cookie may have expired, or its account may not edit this asset",
        _ => "",
    };
    bail!(
        "Roblox did not take the upload ({status}): {}{hint}",
        said.trim()
    )
}

/// Builds the project into a file that is there for `work` alone.
fn with_built<T>(loaded: &LoadedProject, work: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
    let folder = create_unique_directory(&std::env::temp_dir(), "renium-upload-")?;
    let file = folder.join(match loaded.project.build_target {
        Some(_) => "model.rbxm",
        None => "place.rbxl",
    });
    let done = build_once(loaded, &BuildArgs::of(loaded, &file), &file, false, None)
        .and_then(|_| work(&file));
    let _ = std::fs::remove_dir_all(folder);
    done
}

fn upload_model(loaded: &LoadedProject, asset: i64) -> Result<()> {
    let uploaded = with_built(loaded, |model| {
        asked_of_roblox(json!({
            "method": "PATCH",
            "path": format!("/assets/v1/assets/{asset}"),
            "jsonParts": { "request": { "assetId": asset.to_string() } },
            "files": { "fileContent": model },
            "contentType": "model/x-rbxm",
        }))
    })?;
    let taken = is_taken(uploaded)?;
    let text = match taken {
        true => format!("Uploaded the model as a new version of asset {asset}"),
        false => format!("Uploaded the model for asset {asset}; Roblox still works on it"),
    };
    crate::emit_global_output(
        &json!({ "ok": true, "assetId": asset, "done": taken }),
        &text,
    )
}

fn asked_of_roblox(request: Value) -> Result<Value> {
    let nobody = cloud::CloudIdentity::default();
    let answer = cloud::execute_one(nobody, cloud::DEFAULT_KEY_ENV, None, false, request);
    answer.map_err(cloud::command::cloud_error)
}

/// Waits until Roblox took what an upload gave it, a minute at most.
fn is_taken(uploaded: Value) -> Result<bool> {
    let body = |answer: Value| answer.get("body").cloned().unwrap_or(answer);
    let mut operation = body(uploaded);
    let path = operation["path"].as_str().unwrap_or_default().to_string();
    for _ in 0..30 {
        if let Some(error) = operation.get("error").filter(|error| !error.is_null()) {
            bail!("Roblox rejected the model: {error}");
        }
        if operation["done"] == true || !path.starts_with("operations/") {
            return Ok(true);
        }
        thread::sleep(Duration::from_secs(2));
        operation = body(asked_of_roblox(json!({
            "method": "GET",
            "path": format!("/assets/v1/{path}"),
        }))?);
    }
    Ok(false)
}

/// Takes a place file into the project, whatever the files hold.
pub(crate) fn syncback(args: RojoSyncbackArgs, project: Option<&Path>) -> Result<()> {
    if crate::system::files::path_extension_is(&args.input, &["rbxm", "rbxmx"]) {
        bail!(
            "This takes a place file; `rbx bim SERVICE PATH --model {}` puts a model into the project",
            crate::system::files::path_word(&args.input)
        );
    }
    let loaded = config::load_project(project, None)?;
    let input = crate::system::files::absolutize_for_daemon(&args.input);
    let (input, root) = (input.to_string_lossy(), loaded.root.to_string_lossy());
    if args.list || args.dry_run {
        run_line(&["cmp", &input], Some(&loaded.path))?;
    }
    if args.dry_run {
        return Ok(());
    }
    if !args.non_interactive {
        eprint!(
            "This replaces what the files of '{}' hold. Is this okay? (Y/N): ",
            project_name(&loaded)
        );
        std::io::stderr().flush()?;
        let mut answer = String::new();
        crate::app::context::with_stdin_reader(|input| input.read_line(&mut answer))?;
        match answer.trim() {
            "y" | "Y" => {}
            "" => bail!("Nothing was written: answer with y, or pass -y"),
            _ => {
                eprintln!("Nothing was written");
                return Ok(());
            }
        }
    }
    run_line(
        &["pi", &input, "--replace-local", "-r", &root],
        Some(&loaded.path),
    )
}

/// What `rojo init --kind` starts a project of.
#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum RojoKind {
    Place,
    Model,
    Plugin,
}

/// Whether a command is meant as Rojo's. Its scripts and its editor extension
/// take any word on stderr for a failure and expect no other file than the one
/// they name, so nothing else of Renium's is brought up to date beside it.
pub(crate) fn is_rojos(command: &Commands, names_project: bool) -> bool {
    match command {
        Commands::Build(_) => names_project || called_as_rojo(),
        Commands::RojoServe(_)
        | Commands::RojoSourcemap(_)
        | Commands::RojoSyncback(_)
        | Commands::RojoUpload(_) => true,
        _ => false,
    }
}

/// Whether the name this was called by is Rojo's. A tool manager runs its
/// tools under their own names, so there it is the name of its own program.
pub(crate) fn called_as_rojo() -> bool {
    let is_rojo = |program: &Path| {
        let name = program.file_stem().and_then(|name| name.to_str());
        name.is_some_and(|name| name.eq_ignore_ascii_case("rojo"))
    };
    if std::env::args_os()
        .next()
        .is_some_and(|name| is_rojo(Path::new(&name)))
    {
        return true;
    }
    caller_name().is_some_and(|name| is_rojo(Path::new(name.trim())))
}

/// The name of the program that started this one.
#[cfg(windows)]
fn caller_name() -> Option<String> {
    let processes = crate::system::processes::running().ok()?;
    let at = |pid| processes.iter().find(|process| process.pid == pid);
    Some(at(at(std::process::id())?.parent)?.name.clone())
}

#[cfg(target_os = "macos")]
fn caller_name() -> Option<String> {
    let caller = std::os::unix::process::parent_id().cast_signed();
    let mut name = [0_u8; 256];
    // SAFETY: the call writes no more than the size it is given.
    let length = unsafe { libc::proc_name(caller, name.as_mut_ptr().cast(), 256) };
    let name = name.get(..usize::try_from(length).ok()?)?;
    Some(String::from_utf8_lossy(name).into_owned())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn caller_name() -> Option<String> {
    let caller = std::os::unix::process::parent_id();
    std::fs::read_to_string(format!("/proc/{caller}/comm")).ok()
}

/// Whether a folder holds a project of Renium's or of Rojo's.
pub(crate) fn holds_a_project(root: &Path) -> Result<bool> {
    let own = config::renium_project_file(root)?.is_some();
    Ok(own || root.is_dir() && !config::rojo_project_files(root)?.is_empty())
}

/// Puts down what a new Rojo project of a kind begins with. Files that are
/// there stay as they are, and a `src` that is there gets no scripts.
pub(crate) fn start_project(root: &Path, kind: RojoKind) -> Result<()> {
    if holds_a_project(root)? {
        bail!(
            "{} holds a project already; `rbx init` without --kind takes it over",
            root.display()
        );
    }
    let name = root
        .file_name()
        .map_or("game".into(), |name| name.to_string_lossy());
    let tree = match kind {
        RojoKind::Place => json!({
            "$className": "DataModel",
            "ReplicatedStorage": { "Shared": { "$path": "src/shared" } },
            "ServerScriptService": { "Server": { "$path": "src/server" } },
            "StarterPlayer": { "StarterPlayerScripts": { "Client": { "$path": "src/client" } } },
            "Workspace": {
                "Baseplate": {
                    "$className": "Part",
                    "$properties": {
                        "Anchored": true,
                        "Color": [0.38823, 0.37254, 0.38823],
                        "Locked": true,
                        "Position": [0, -10, 0],
                        "Size": [512, 20, 512]
                    }
                }
            }
        }),
        RojoKind::Model | RojoKind::Plugin => json!({ "$path": "src" }),
    };
    let has_sources = root.join("src").exists();
    let project = serde_json::to_string_pretty(&json!({ "name": name, "tree": tree }))? + "\n";
    let hello = |from: &str| format!("print(\"Hello world, from {from}!\")\n");
    let module = "return function()\n\tprint(\"Hello, world!\")\nend\n".to_string();
    let scripts = match kind {
        RojoKind::Place => vec![
            ("src/shared/Hello.luau", module),
            ("src/server/init.server.luau", hello("server")),
            ("src/client/init.client.luau", hello("client")),
        ],
        RojoKind::Model => vec![("src/init.luau", module)],
        RojoKind::Plugin => vec![("src/init.server.luau", hello("plugin"))],
    };
    let built = match kind {
        RojoKind::Place => format!("/{name}.rbxl\n/{name}.rbxlx\n"),
        RojoKind::Model | RojoKind::Plugin => format!("/{name}.rbxm\n/{name}.rbxmx\n"),
    };
    let ignored = format!("{built}/*.rbxlx.lock\n/*.rbxl.lock\nsourcemap.json\n");
    let project = ("default.project.json", project);
    let own = [project, (".gitignore", ignored)];
    let scripts = scripts.into_iter().filter(|_| !has_sources);
    for (path, text) in own.into_iter().chain(scripts) {
        let path = root.join(path);
        if !path.exists() {
            std::fs::create_dir_all(path.parent().unwrap_or(root))?;
            std::fs::write(&path, text)
                .with_context(|| format!("Failed to write {}", path.display()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::sourcemap::{is_left_to_rojo, rojo_sourcemap_command};
    use crate::project::workflows::run_build;
    use crate::tests::support::temp_dir;
    use std::fs;

    fn command(line: &str) -> Commands {
        let line = line.split(' ').map(str::to_string).collect::<Vec<_>>();
        crate::cli::queue::read(&line).unwrap_or_else(|error| panic!("{line:?}: {error}"))
    }

    fn put(root: &Path, files: &[(&str, &str)]) {
        for (path, text) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    }

    #[test]
    fn the_command_lines_of_rojo_name_their_project() {
        for line in [
            "build X.project.json -o a.rbxl",
            "build X.project.json --output a.rbxm --watch",
            "build -o a.rbxm X.project.json",
            "build --plugin X.project.json",
            "build X.project.json -p Mine.rbxm",
            "serve X.project.json --port 34873 --address 0.0.0.0",
            "sourcemap X.project.json -o sourcemap.json --include-non-scripts --watch --absolute",
            "upload X.project.json --asset_id 1 --universe_id 2 --api_key K",
            "upload X.project.json --asset-id 1 --skip-publish",
            "syncback X.project.json --input a.rbxl --list -y",
        ] {
            let project = take_project(&mut command(line));
            assert_eq!(project, Some("X.project.json".into()), "{line}");
        }
        for line in [
            "build",
            "build -o a.rbxl",
            "build a.rbxl",
            "build --plugin",
            "serve",
        ] {
            assert_eq!(take_project(&mut command(line)), None, "{line}");
        }
        for line in ["init --kind plugin --skip-git", "plugin install", "doc"] {
            command(line);
        }
    }

    #[test]
    fn a_build_leaves_the_packages_and_the_sourcemap_of_a_team_alone() -> Result<()> {
        let root = temp_dir("rojo-build");
        let _clean = OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        put(
            &root,
            &[
                (
                    "default.project.json",
                    r#"{"name":"Lib","tree":{"$path":"src"}}"#,
                ),
                (
                    "dev.project.json",
                    r#"{"name":"Dev","tree":{"$path":"src"}}"#,
                ),
                ("src/init.luau", "return {}\n"),
                ("src/Notes.txt", "text"),
                (
                    "wally.toml",
                    "[package]\nname = \"a/b\"\nversion = \"0.1.0\"\nregistry = \"x\"\nrealm = \"shared\"\n",
                ),
                ("package.json", r#"{"devDependencies":{"roblox-ts":"3"}}"#),
            ],
        );
        let project = |name: &str| root.join(name);
        let map = |name: &str| {
            let args = RojoSourcemapArgs {
                project: None,
                output: Some(root.join("sourcemap.json")),
                include_non_scripts: false,
                watch: false,
                absolute: false,
            };
            rojo_sourcemap_command(args, Some(&project(name)))
        };
        map("dev.project.json")?;
        let own = config::load_project(Some(&project("default.project.json")), None)?;
        assert!(is_left_to_rojo(&own));
        let made = fs::read_to_string(root.join("sourcemap.json"))?;
        assert_eq!(
            serde_json::from_str::<Value>(&made)?,
            json!({
                "name": "Dev",
                "className": "ModuleScript",
                "filePaths": ["src/init.luau", "dev.project.json"]
            })
        );
        let Commands::Build(mut args) = command("build") else {
            panic!("no build");
        };
        args.output = Some(root.join("Lib.rbxm"));
        run_build(args, Some(&project("default.project.json")))?;
        assert!(root.join("Lib.rbxm").is_file());
        assert_eq!(fs::read_to_string(root.join("sourcemap.json"))?, made);
        for unasked in ["wally.lock", "Packages", "instances", "AGENTS.md"] {
            assert!(!root.join(unasked).exists(), "{unasked}");
        }
        map("default.project.json")?;
        assert!(is_left_to_rojo(&own), "a library's map begins with it");
        put(
            &root,
            &[(
                "default.project.json",
                r#"{"name":"Game","tree":{"$className":"DataModel","ReplicatedStorage":{"$path":"src"}}}"#,
            )],
        );
        map("default.project.json")?;
        let own = config::load_project(Some(&project("default.project.json")), None)?;
        assert!(!is_left_to_rojo(&own));
        Ok(())
    }

    #[test]
    fn what_rojo_leaves_unsaid_is_no_mistake() -> Result<()> {
        let root = temp_dir("rojo-unsaid");
        let _clean = OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        put(
            &root,
            &[
                (
                    "default.project.json",
                    r#"{"name":"Unsaid","tree":{"$className":"DataModel","ReplicatedStorage":{"$path":"DevPackages","Lib":{"$path":"src"}},"Workspace":{"Gone":{"$className":"Folder","$path":"gone"}}}}"#,
                ),
                (
                    "src/Gui.model.json",
                    r#"{"className":"ScreenGui","children":[{"className":"TextLabel"}]}"#,
                ),
            ],
        );
        let project = root.join("default.project.json");
        let loaded = config::load_project(Some(&project), None)?;
        let place = root.join("game.rbxlx");
        build_once(
            &loaded,
            &BuildArgs::of(&loaded, &place),
            &place,
            false,
            None,
        )?;
        let text = fs::read_to_string(&place)?;
        for name in ["TextLabel", "Gone", "Lib"] {
            let named = format!("<string name=\"Name\">{name}</string>");
            assert!(text.contains(&named), "{name}");
        }
        fs::write(
            &project,
            r#"{"name":"Unsaid","tree":{"$className":"DataModel","ReplicatedStorage":{"Lib":{"$path":"gone"}}}}"#,
        )?;
        let loaded = config::load_project(Some(&project), None)?;
        assert!(
            build_once(
                &loaded,
                &BuildArgs::of(&loaded, &place),
                &place,
                false,
                None
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn sourcemap_means_sm_unless_it_is_written_as_rojos() {
        for line in [
            "sourcemap",
            "sourcemap --watch -o map.json",
            "sourcemap --filter Net --stdout",
        ] {
            assert!(
                matches!(command(line), Commands::GenerateSourcemap(_)),
                "{line}"
            );
        }
        for line in [
            "sourcemap X.project.json -o map.json",
            "sourcemap --include-non-scripts",
        ] {
            assert!(
                matches!(command(line), Commands::RojoSourcemap(_)),
                "{line}"
            );
        }
    }

    #[test]
    fn a_folder_with_sources_gets_no_scripts_and_one_with_a_project_nothing() -> Result<()> {
        let root = temp_dir("rojo-there");
        let _clean = OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        put(&root, &[("src/server/Main.server.luau", "print(1)")]);
        start_project(&root, RojoKind::Place)?;
        assert!(!root.join("src/server/init.server.luau").exists());
        let made = fs::read(root.join("default.project.json"))?;
        assert!(start_project(&root, RojoKind::Model).is_err());
        assert_eq!(fs::read(root.join("default.project.json"))?, made);
        Ok(())
    }

    #[test]
    fn an_upload_waits_for_what_roblox_says() {
        assert!(is_taken(json!({ "body": { "path": "operations/1", "done": true } })).unwrap());
        assert!(is_taken(json!({ "body": { "assetId": "5" } })).unwrap());
        let refused = json!({ "body": { "path": "operations/1", "done": true, "error": { "message": "moderated" } } });
        assert!(
            is_taken(refused)
                .unwrap_err()
                .to_string()
                .contains("moderated")
        );
    }

    /// Answers one request after another with what `answers` holds, and gives
    /// back what was asked.
    fn stand_in(answers: Vec<&'static str>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{BufRead as _, Read as _};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/Data/Upload.ashx", server.local_addr().unwrap());
        let serve = move || {
            let answer = |answer: &str| {
                let (stream, _) = server.accept().unwrap();
                let mut reader = std::io::BufReader::new(&stream);
                let (mut asked, mut length) = (String::new(), 0);
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if let Some(given) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = given.trim().parse().unwrap();
                    }
                    if line.trim().is_empty() {
                        break;
                    }
                    asked.push_str(&line);
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                asked.push_str(&String::from_utf8(body).unwrap());
                let end = "Connection: close\r\n";
                (&stream)
                    .write_all(answer.replace("END", end).as_bytes())
                    .unwrap();
                asked
            };
            answers.into_iter().map(answer).collect()
        };
        (address, std::thread::spawn(serve))
    }

    #[test]
    fn an_upload_with_a_cookie_answers_the_challenge_of_roblox() {
        let (address, asked) = stand_in(vec![
            "HTTP/1.1 403 Forbidden\r\nX-CSRF-Token: abc\r\nContent-Length: 0\r\nEND\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nEND\r\n5",
        ]);
        send_with_cookie(&address, 5, "made-up", b"<the file>").unwrap();
        let asked = asked.join().unwrap();
        for request in &asked {
            assert!(request.starts_with("POST /Data/Upload.ashx?assetid=5 "));
            assert!(request.contains("Cookie: .ROBLOSECURITY=made-up\r\n"));
            assert!(request.contains("User-Agent: Roblox/WinInet\r\n"));
            assert!(request.ends_with("<the file>"));
        }
        let given = asked.iter().map(|it| it.contains("X-CSRF-Token: abc\r\n"));
        assert_eq!(given.collect::<Vec<_>>(), [false, true]);
    }

    #[test]
    fn a_cookie_goes_nowhere_else_and_a_refusal_is_told() {
        let (address, asked) = stand_in(vec![
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/\r\nContent-Length: 0\r\nEND\r\n",
            "HTTP/1.1 401 Unauthorized\r\nContent-Length: 9\r\nEND\r\nNo access",
        ]);
        let refused = |_| {
            let sent = send_with_cookie(&address, 5, "made-up", b"");
            sent.unwrap_err().to_string()
        };
        let [led_away, refused] = [0, 1].map(refused);
        assert!(led_away.contains("(302)"), "{led_away}");
        assert!(refused.contains("(401): No access. The cookie may have expired"));
        assert!(!refused.contains("made-up"));
        assert_eq!(asked.join().unwrap().len(), 2);
    }

    #[test]
    fn each_kind_of_new_project_builds() -> Result<()> {
        for (kind, file) in [
            (RojoKind::Place, "game.rbxl"),
            (RojoKind::Model, "game.rbxm"),
            (RojoKind::Plugin, "game.rbxm"),
        ] {
            let root = temp_dir("rojo-new");
            let _clean = OnDrop::new(|| {
                let _ = fs::remove_dir_all(&root);
            });
            start_project(&root, kind)?;
            let loaded = config::load_project(Some(&root.join("default.project.json")), None)?;
            let output = root.join(file);
            build_once(
                &loaded,
                &BuildArgs::of(&loaded, &output),
                &output,
                false,
                None,
            )?;
            assert!(output.is_file());
        }
        Ok(())
    }
}
