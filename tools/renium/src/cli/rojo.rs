//! Rojo's own command lines. A project's scripts, tasks, editor extension and
//! tool manager call `rojo`, and where that name leads to Renium they get what
//! Rojo gives them.
use std::cell::RefCell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};
use serde_json::{Value, json};

use super::{BridgeConnectionArgs, Commands};
use crate::automation::commands::daemon_result;
use crate::automation::{DaemonFailure, Failure, op};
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
    let waits = |error: anyhow::Error| match config::load_project(Some(&loaded.path), None) {
        Ok(_) if is_of_the_project(&error) => {
            format!("Not syncing, it goes on once this is repaired: {error:#}")
        }
        Ok(_) => format!("Waiting for Studio: {error:#}"),
        Err(error) => format!("The project cannot be read, it syncs again once it can: {error:#}"),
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
                    Err(error) => waits(error),
                }
            }
            Err(error) => waits(error),
        });
        thread::sleep(LOOK_AGAIN);
    }
}

/// Whether Studio is there and something of the project holds up Live Sync.
fn is_of_the_project(error: &anyhow::Error) -> bool {
    let failure = error.downcast_ref::<DaemonFailure>();
    failure.is_some_and(|failure| {
        ["bad_req", "conflict", "disk_full", "internal", "rejected"].contains(&&*failure.code)
    })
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
    let login = match (&args.cookie, &args.api_key) {
        (Some(cookie), None) => Login::Cookie(CookieLogin::new(cloud::transport::API_ROOT, cookie)),
        (cookie, _) => {
            if cookie.is_some() {
                eprintln!("--api-key is given, so --cookie is not used");
            }
            Login::Key
        }
    };
    let before = std::env::var_os(cloud::DEFAULT_KEY_ENV);
    // The next command of this process has the key it had.
    let _key = OnDrop::new(|| crate::restore_env_var(cloud::DEFAULT_KEY_ENV, before.as_deref()));
    if let Some(key) = &args.api_key {
        crate::restore_env_var(cloud::DEFAULT_KEY_ENV, Some(key.as_ref()));
    }
    let loaded = config::load_project(project, None)?;
    with_built(&loaded, |file| {
        let upload = Upload {
            asset: args.asset_id,
            is_place: loaded.project.build_target.is_none(),
            published: !args.skip_publish,
            file,
        };
        match login.send(&upload) {
            // A key made for an older Rojo may only save places the older way.
            Err(refused)
                if upload.is_place
                    && matches!(login, Login::Key)
                    && matches!(status_of(&refused), Some(401 | 403)) =>
            {
                publish_place(&args, file, &loaded)
            }
            sent => upload.report(&login, sent.map_err(cloud::command::cloud_error)?),
        }
    })
}

fn publish_place(args: &RojoUploadArgs, file: &Path, loaded: &LoadedProject) -> Result<()> {
    let universe = match args.universe_id {
        Some(universe) => universe,
        None => crate::automation::lookup_universe_for_place(args.asset_id)
            .context("Roblox did not tell the universe of the place; pass --universe-id ID")?,
    };
    let (universe, place) = (universe.to_string(), args.asset_id.to_string());
    let file = file.to_string_lossy();
    let mut line = vec!["publish", "--open-cloud", "--universe", &universe];
    line.extend(["--place-id", &place, "--file", &file]);
    line.extend(args.skip_publish.then_some("--saved"));
    run_line(&line, Some(&loaded.path))
}

/// Runs a command line of Renium's own.
pub(crate) fn run_line(line: &[&str], project: Option<&Path>) -> Result<()> {
    let line = line.iter().map(ToString::to_string).collect::<Vec<_>>();
    super::dispatch::dispatch(super::queue::read(&line)?, project)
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

/// A file that takes the place of an asset.
struct Upload<'a> {
    asset: i64,
    is_place: bool,
    published: bool,
    file: &'a Path,
}

impl Upload<'_> {
    fn request(&self) -> Value {
        json!({ "assetId": self.asset.to_string(), "published": self.published })
    }

    fn content_type(&self) -> &'static str {
        match self.is_place {
            true => "model/x-rbxl",
            false => "model/x-rbxm",
        }
    }

    /// Tells what became of the upload once Roblox is through with it.
    fn report(&self, login: &Login, started: Value) -> Result<()> {
        let asset = self.asset;
        let finished = login.finished(started)?;
        let mut text = match (self.is_place, self.published) {
            (true, true) => format!("Published the project to place {asset}"),
            (true, false) => format!("Saved the project to place {asset} without publishing it"),
            (false, _) => format!("Uploaded the model as a new version of asset {asset}"),
        };
        let revision = (finished.as_ref())
            .and_then(|operation| operation.pointer("/response/revisionId"))
            .cloned();
        match (&finished, revision.as_ref().and_then(Value::as_str)) {
            (None, _) => text.push_str("; Roblox still works on it"),
            (_, Some(revision)) => text.push_str(&format!(" (version {revision})")),
            _ => {}
        }
        crate::emit_global_output(
            &json!({ "ok": true, "assetId": asset, "done": finished.is_some(), "revision": revision }),
            &text,
        )
    }
}

/// What an upload goes to Roblox with.
enum Login {
    Key,
    Cookie(CookieLogin),
}

impl Login {
    fn send(&self, upload: &Upload) -> Result<Value, Failure> {
        match self {
            Self::Key => asked_of_roblox(json!({
                "method": "PATCH",
                "path": format!("/assets/v1/assets/{}", upload.asset),
                "jsonParts": { "request": upload.request() },
                "files": { "fileContent": upload.file },
                "contentType": upload.content_type(),
            })),
            Self::Cookie(login) => login.send(upload),
        }
    }

    fn operation(&self, path: &str) -> Result<Value, Failure> {
        match self {
            Self::Key => asked_of_roblox(json!({
                "method": "GET",
                "path": format!("/assets/v1/{path}"),
            })),
            Self::Cookie(login) => login.ask("GET", path, None),
        }
    }

    /// Waits until Roblox took what an upload gave it, for five minutes at
    /// most, as Rojo does.
    fn finished(&self, started: Value) -> Result<Option<Value>> {
        let body = |answer: Value| answer.get("body").cloned().unwrap_or(answer);
        let mut operation = body(started);
        let path = operation["path"].as_str().unwrap_or_default().to_string();
        let (since, mut wait) = (Instant::now(), Duration::from_millis(250));
        loop {
            if let Some(error) = operation.get("error").filter(|error| !error.is_null()) {
                bail!("Roblox rejected the upload: {error}");
            }
            if operation["done"] == true || !path.starts_with("operations/") {
                return Ok(Some(operation));
            }
            if since.elapsed() > Duration::from_secs(300) {
                return Ok(None);
            }
            thread::sleep(wait);
            wait = (wait * 2).min(Duration::from_secs(5));
            match self.operation(&path) {
                Ok(answer) => operation = body(answer),
                Err(limited) if status_of(&limited) == Some(429) => {}
                Err(failure) => return Err(cloud::command::cloud_error(failure)),
            }
        }
    }
}

fn asked_of_roblox(request: Value) -> Result<Value, Failure> {
    let nobody = cloud::CloudIdentity::default();
    cloud::execute_one(nobody, cloud::DEFAULT_KEY_ENV, None, false, request)
}

fn status_of(failure: &Failure) -> Option<u64> {
    failure.0.d.as_ref()?.get("status")?.as_u64()
}

/// The login of a browser, which Roblox takes at an address of its own.
struct CookieLogin {
    agent: ureq::Agent,
    root: String,
    cookie: String,
    /// What Roblox wants to have back before it takes a change.
    token: RefCell<Option<String>>,
}

impl CookieLogin {
    fn new(root: &str, cookie: &str) -> Self {
        // Another address, which an answer may lead to, must not get the cookie.
        let agent = crate::system::tools::web()
            .redirects(0)
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(Duration::from_secs(120))
            .timeout_write(Duration::from_secs(120))
            .build();
        Self {
            agent,
            root: format!("{root}/assets/user-auth/v1"),
            cookie: format!(".ROBLOSECURITY={}", cloud::keys::clean_secret(cookie)),
            token: RefCell::default(),
        }
    }

    fn send(&self, upload: &Upload) -> Result<Value, Failure> {
        let unread = |error| Failure::new("bad_req", format!("{error}"), false, "upload");
        let bytes = std::fs::read(upload.file).map_err(unread)?;
        let name = match upload.is_place {
            true => "place.rbxl",
            false => "model.rbxm",
        };
        let (boundary, body) =
            cloud::assets::multipart_body(&upload.request(), name, upload.content_type(), &bytes);
        let kind = format!("multipart/form-data; boundary={boundary}");
        let path = format!("assets/{}", upload.asset);
        self.ask("PATCH", &path, Some((&kind, &body)))
    }

    fn ask(&self, method: &str, path: &str, body: Option<(&str, &[u8])>) -> Result<Value, Failure> {
        let failed = |text: String| Failure::new("cloud_http", text, false, "upload");
        let send = || {
            let mut request = (self.agent.request(method, &format!("{}/{path}", self.root)))
                .set("Cookie", &self.cookie)
                .set("User-Agent", "Renium");
            if let Some(token) = &*self.token.borrow() {
                request = request.set("X-CSRF-Token", token);
            }
            let sent = match body {
                Some((kind, bytes)) => request.set("Content-Type", kind).send_bytes(bytes),
                None => request.call(),
            };
            match sent {
                Ok(answer) | Err(ureq::Error::Status(_, answer)) => Ok(answer),
                // The error itself repeats the cookie.
                Err(error) if error.kind() == ureq::ErrorKind::BadHeader => {
                    Err(failed("The cookie holds a character no request can".into()))
                }
                Err(error) => {
                    let error = crate::system::tools::request_failure(error);
                    Err(failed(format!("Roblox was not reached: {error}")))
                }
            }
        };
        let mut answer = send()?;
        let token = answer.header("X-CSRF-Token").map(str::to_string);
        if token.is_some() && answer.status() == 403 {
            self.token.replace(token);
            answer = send()?;
        }
        let status = answer.status();
        let said = answer.into_string().unwrap_or_default();
        if (200..300).contains(&status) {
            return serde_json::from_str(&said)
                .map_err(|_| failed("Roblox gave an answer that is not JSON".into()));
        }
        let hint = match status {
            401 | 403 => ". The cookie may have expired, or its account may not edit this asset",
            _ => "",
        };
        Err(failed(format!(
            "Roblox did not take the upload ({status}): {}{hint}",
            said.trim()
        ))
        .detail(json!({ "status": status })))
    }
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
    use crate::system::listing::Listing;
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

    #[cfg(unix)]
    #[test]
    fn the_program_that_started_this_one_has_a_name() {
        let name = caller_name().unwrap();
        assert!(!name.trim().is_empty() && !name.contains('\0'), "{name:?}");
    }

    #[test]
    fn a_program_knows_which_one_started_it() {
        let test = "cli::rojo::tests::a_program_knows_which_one_started_it";
        if crate::tests::support::runs_in_its_own_process(test) {
            let own = std::env::current_exe().unwrap();
            let own = own.file_name().unwrap().to_string_lossy();
            // Linux keeps the first 15 letters of a name.
            let caller = caller_name().unwrap();
            let caller = caller.trim();
            assert!(caller.len() > 5 && own.starts_with(caller), "{caller}");
        }
    }

    #[test]
    fn a_fault_of_the_files_is_no_wait_for_studio() {
        for (code, of_the_project) in [("internal", true), ("no_studio", false), ("busy", false)] {
            let failure = Failure::new(code, "x", false, "context");
            let error = anyhow::Error::from(DaemonFailure::from(failure.0));
            assert_eq!(
                is_of_the_project(&error.context("y")),
                of_the_project,
                "{code}"
            );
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
                ("src/Docs/Words.txt", "text"),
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
                r#"{"name":"Obby","tree":{"$className":"DataModel","ReplicatedStorage":{"$path":"src"}}}"#,
            )],
        );
        map("default.project.json")?;
        let made: Value = serde_json::from_str(&fs::read_to_string(root.join("sourcemap.json"))?)?;
        assert_eq!(made["name"], json!("Obby"));
        let own = config::load_project(Some(&project("default.project.json")), None)?;
        assert!(!is_left_to_rojo(&own));
        map("dev.project.json")?;
        assert!(is_left_to_rojo(&own), "one of another project file");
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
    fn files_with_comments_are_read_under_either_ending() -> Result<()> {
        let root = temp_dir("rojo-jsonc");
        let _clean = OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        put(
            &root,
            &[
                (
                    "default.project.jsonc",
                    r#"{"name":"C","tree":{"$className":"DataModel","ReplicatedStorage":{"$path":"src"}}}"#,
                ),
                ("src/Prices.jsonc", "{\n // coins\n \"sword\": 5,\n}"),
                (
                    "src/Coin.model.jsonc",
                    r#"{ "className": "Part", /* gold */ "children": [{ "name": "Shine", "className": "Sparkles" }] }"#,
                ),
                (
                    "src/Kit/init.meta.jsonc",
                    r#"{"className":"Configuration"}"#,
                ),
                (
                    "src/lib/default.project.jsonc",
                    r#"{"name":"lib","tree":{"$path":"in"}}"#,
                ),
                ("src/lib/in/init.luau", "return 1"),
                (
                    "src/other.project.jsonc",
                    r#"{"name":"other","tree":{"$className":"Model"}}"#,
                ),
            ],
        );
        let loaded = config::load_project(Some(&root.join("default.project.jsonc")), None)?;
        let place = root.join("game.rbxlx");
        build_once(
            &loaded,
            &BuildArgs::of(&loaded, &place),
            &place,
            false,
            None,
        )?;
        let text = fs::read_to_string(&place)?;
        for (class, name) in [
            ("ModuleScript", "Prices"),
            ("Part", "Coin"),
            ("Sparkles", "Shine"),
            ("Configuration", "Kit"),
            ("ModuleScript", "lib"),
            ("Model", "other"),
        ] {
            let made = text.split("<Item ").any(|item| {
                item.starts_with(&format!("class=\"{class}\""))
                    && item.contains(&format!("<string name=\"Name\">{name}</string>"))
            });
            assert!(made, "{class} {name} in {text}");
        }
        assert!(text.contains("sword"));
        Ok(())
    }

    /// Perforce keeps files read-only that nobody edits.
    #[test]
    fn a_read_only_script_that_changed_is_taken_into_the_kept_copy() -> Result<()> {
        let root = temp_dir("rojo-read-only");
        let _clean = OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        let project =
            r#"{"name":"R","tree":{"$className":"DataModel","ReplicatedStorage":{"$path":"src"}}}"#;
        put(
            &root,
            &[("default.project.json", project), ("src/A.luau", "")],
        );
        let loaded = config::load_project(Some(&root.join("default.project.json")), None)?;
        let script = root.join("src/A.luau");
        for text in ["return 1", "return 22", "return 333"] {
            let _ = fs::remove_file(&script);
            put(&root, &[("src/A.luau", text)]);
            let mut rights = fs::metadata(&script)?.permissions();
            rights.set_readonly(true);
            fs::set_permissions(&script, rights)?;
            let stage = config::stage_to_read(&loaded, None)?;
            let staged = stage.service_folders()?[0].join("A.luau");
            assert_eq!(fs::read_to_string(&staged)?, text);
        }
        Ok(())
    }

    #[test]
    fn a_rename_in_case_only_arrives_there_and_back() -> Result<()> {
        // A build leaves the scripts at their sources, a push copies them.
        for builds in [false, true] {
            let root = temp_dir("rojo-case");
            let _clean = OnDrop::new(|| {
                let _ = fs::remove_dir_all(&root);
            });
            // Windows finds the folder in any case, so a project file may spell it so.
            let folder = if cfg!(windows) { "SRC" } else { "src" };
            let project = r#"{"name":"C","tree":{"$className":"DataModel","ReplicatedStorage":{"$path":"FOLDER"}}}"#
                .replace("FOLDER", folder);
            put(
                &root,
                &[
                    ("default.project.json", &project),
                    ("src/Config.luau", "return 1"),
                    ("src/Kit/Tool.luau", "return 2"),
                ],
            );
            let loaded = config::load_project(Some(&root.join("default.project.json")), None)?;
            let names = || -> Result<Vec<String>> {
                let stage = match builds {
                    true => config::stage_to_build(&loaded)?,
                    false => config::stage_to_read(&loaded, None)?,
                };
                let service = stage.service_folders()?[0].clone();
                let listing = Listing::anew(&service);
                let below = |path: &PathBuf| {
                    let below = path.strip_prefix(&service).unwrap().to_string_lossy();
                    below.replace('\\', "/")
                };
                let all = (listing.folders_under(&service).iter()).chain(listing.under(&service));
                let mut names = all.map(below).collect::<Vec<_>>();
                names.retain(|name| !name.is_empty() && !name.ends_with(".renium"));
                names.sort_by_key(|name| name.to_lowercase());
                Ok(names)
            };
            assert_eq!(names()?, ["Config.luau", "Kit", "Kit/Tool.luau"]);
            // Wine leaves a file as it is where only the case of its name changes.
            let rename = |from: &str, to: &str| -> Result<()> {
                fs::rename(root.join("src").join(from), root.join("aside"))?;
                Ok(fs::rename(root.join("aside"), root.join("src").join(to))?)
            };
            for (from, to) in [
                ("Config.luau", "config.luau"),
                ("config.luau", "Config.luau"),
            ] {
                rename(from, to)?;
                assert_eq!(names()?, [to, "Kit", "Kit/Tool.luau"], "{builds}");
            }
            for (from, to) in [("Kit", "kit"), ("kit", "Kit")] {
                rename(from, to)?;
                let tool = format!("{to}/Tool.luau");
                assert_eq!(names()?, ["Config.luau", to, tool.as_str()], "{builds}");
            }
        }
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
        let finished = |answer: Value| Login::Key.finished(answer);
        let done = json!({ "body": { "path": "operations/1", "done": true } });
        assert!(finished(done).unwrap().is_some());
        assert!(
            finished(json!({ "body": { "assetId": "5" } }))
                .unwrap()
                .is_some()
        );
        let refused = json!({ "body": { "path": "operations/1", "done": true, "error": { "message": "moderated" } } });
        let refused = finished(refused).unwrap_err().to_string();
        assert!(refused.contains("moderated"), "{refused}");
    }

    /// Answers one request after another with what `answers` holds, and gives
    /// back what was asked.
    fn stand_in(answers: Vec<&'static str>) -> (String, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{BufRead as _, Read as _};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", server.local_addr().unwrap());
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

    fn upload_of(file: &Path) -> Upload<'_> {
        Upload {
            asset: 5,
            is_place: true,
            published: false,
            file,
        }
    }

    #[test]
    fn an_upload_with_a_cookie_answers_the_challenge_of_roblox() {
        let root = temp_dir("rojo-cookie");
        let _clean = OnDrop::new(|| {
            let _ = fs::remove_dir_all(&root);
        });
        put(&root, &[("place.rbxl", "<the file>")]);
        let (address, asked) = stand_in(vec![
            "HTTP/1.1 403 Forbidden\r\nX-CSRF-Token: abc\r\nContent-Length: 0\r\nEND\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 23\r\nEND\r\n{\"path\":\"operations/7\"}",
            "HTTP/1.1 200 OK\r\nContent-Length: 43\r\nEND\r\n{\"done\":true,\"response\":{\"revisionId\":\"3\"}}",
        ]);
        let login = Login::Cookie(CookieLogin::new(&address, "made-up"));
        let started = login
            .send(&upload_of(&root.join("place.rbxl")))
            .ok()
            .unwrap();
        let finished = login.finished(started).unwrap().unwrap();
        assert_eq!(finished["response"]["revisionId"], "3");
        let asked = asked.join().unwrap();
        for request in &asked[..2] {
            assert!(request.starts_with("PATCH /assets/user-auth/v1/assets/5 "));
            assert!(request.contains("{\"assetId\":\"5\",\"published\":false}"));
            assert!(request.contains("Content-Type: model/x-rbxl\r\n\r\n<the file>\r\n"));
        }
        assert!(asked[2].starts_with("GET /assets/user-auth/v1/operations/7 "));
        assert!((asked.iter()).all(|it| it.contains("Cookie: .ROBLOSECURITY=made-up\r\n")));
        let given = asked.iter().map(|it| it.contains("X-CSRF-Token: abc\r\n"));
        assert_eq!(given.collect::<Vec<_>>(), [false, true, true]);
    }

    #[test]
    fn a_cookie_goes_nowhere_else_and_a_refusal_is_told() {
        let (address, asked) = stand_in(vec![
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:9/\r\nContent-Length: 0\r\nEND\r\n",
            "HTTP/1.1 401 Unauthorized\r\nContent-Length: 9\r\nEND\r\nNo access",
        ]);
        let login = CookieLogin::new(&address, "made-up");
        let refused = |_| login.ask("GET", "operations/7", None).unwrap_err().0.m;
        let [led_away, refused] = [0, 1].map(refused);
        assert!(led_away.contains("(302)"), "{led_away}");
        assert!(refused.contains("(401): No access. The cookie may have expired"));
        assert!(!refused.contains("made-up"));
        assert_eq!(asked.join().unwrap().len(), 2);
        let broken = CookieLogin::new(&address, "made\nup");
        let broken = broken.ask("GET", "operations/7", None).unwrap_err().0.m;
        assert!(!broken.contains("up"), "{broken}");
        assert!(
            CookieLogin::new(&address, "made-up\r\n")
                .cookie
                .ends_with("=made-up")
        );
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
