use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use clap::Args;
use serde_json::{Map, Value, json};

use super::presence::STUDIO_CONNECT_WAIT;
use super::tools::{ScriptMapping, has_script_extension, resolve_read_target};
use super::{Failure, client, op};
use crate::app;
use crate::cli::{BridgeConnectionArgs, CameraArgs, ScreenReadArgs, ShotArgs};
use crate::cloud;
use crate::daemon::{daemon_control_request, daemon_project_root};
use crate::project::{config, workflows};
use crate::studio::automation::recording_review::{Tell, review};
use crate::studio::headless::Session;
use crate::studio::renium::Kind;
use crate::system::captures::is_image_file_name;
use crate::system::files::place_file_path;
use crate::system::picture::shares;

const STATUS_DEADLINE: Duration = Duration::from_secs(10);

/// A Studio whose daemon has ended can go to another one first, which passes it
/// on to the one that asks for it.
const PASSED_ON_WITHIN: Duration = Duration::from_secs(1);

/// After a launch (or the reuse of an open Studio), waits until that process
/// is connected as an Edit client or gives up, so the next command finds a
/// connected runtime. `so` and `ro` return at once with `--no-wait`.
pub(crate) fn wait_for_launched_studio(
    project: Option<&Path>,
    result: &mut Value,
    wait_seconds: f64,
) -> Result<()> {
    let Some(pid) = result
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|pid| u32::try_from(pid).ok())
    else {
        return Ok(());
    };
    let root = daemon_project_root(project);
    let started = Instant::now();
    let mut note = super::presence::WaitNote::new();
    let mut window = crate::daemon::questions::AtStart::new();
    let wait = if wait_seconds.is_finite() {
        wait_seconds.clamp(STUDIO_CONNECT_WAIT.as_secs_f64(), 3600.0)
    } else {
        STUDIO_CONNECT_WAIT.as_secs_f64()
    };
    let deadline = started + Duration::from_secs_f64(wait);
    let mut delay = Duration::ZERO;
    let mut empty_probes = 0;
    let mut lowest = crate::system::memory();
    let answers = (result["alreadyOpen"] == true).then_some(pid);
    let mut log = None;
    let session = crate::studio::headless::of(pid);
    loop {
        let asked = Instant::now();
        let memory = crate::system::memory();
        if memory.free < lowest.free {
            lowest = memory;
        }
        let wait_for = json!({
            "answers": answers, "connects": pid, "waitSeconds": delay.as_secs_f64(),
        });
        let clients = daemon_control_request(op::STUDIOS, root, wait_for, false)?
            .get("clients")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if clients.iter().any(|client| {
            client["pid"].as_u64() == Some(u64::from(pid)) && client["role"] == "edit"
        }) {
            let object = result
                .as_object_mut()
                .context("Studio launch result must be an object")?;
            object.insert("connected".to_string(), json!(true));
            object.insert(
                "connectSeconds".to_string(),
                json!((started.elapsed().as_secs_f64() * 10.0).round() / 10.0),
            );
            return Ok(());
        }
        if answers.is_some() {
            match workflows::works_elsewhere(pid) {
                None => workflows::expect_launched_studio(pid),
                Some(why) if started.elapsed() > PASSED_ON_WITHIN => bail!("{why}"),
                Some(_) => {}
            }
        }
        thread::sleep(delay.saturating_sub(asked.elapsed()));
        let diagnosis = crate::studio::diagnosis::diagnose_pid(&clients, pid);
        let verdict = diagnosis["verdict"].as_str().unwrap_or_default();
        let listed = |key: &str| {
            diagnosis[key]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item["pid"] == json!(pid)))
        };
        // Two empty probes in a row distinguish an exited Studio from a
        // process listing that failed once.
        if crate::studio::diagnosis::studio_process_ids().contains(&pid) {
            empty_probes = 0;
            log = log.or_else(|| crate::studio::diagnosis::studio_log_for_process(pid, None));
        } else {
            empty_probes += 1;
            if empty_probes >= 2 {
                let why = (session.as_ref().and_then(Session::failure)).unwrap_or_else(|| {
                    let again = crate::studio::diagnosis::IF_IT_ENDS_AGAIN;
                    format!("Run the command again{again}")
                });
                let why = why.trim_end_matches('.');
                let log = log.map(|log| format!(" Its log is {}.", log.display()));
                bail!(
                    "Studio (pid {pid}) ended before it had opened the place. {why}.{}{}",
                    crate::daemon::shortage::shortage(&lowest),
                    log.unwrap_or_default()
                );
            }
        }
        if let Some(reason) = diagnosis["panelBlock"].as_str() {
            bail!("{reason} Check the connection with `rbx ro --check`");
        }
        if diagnosis["lastProgress"]
            .as_str()
            .is_some_and(|s| s.starts_with("Team Create disconnected"))
        {
            bail!("{verdict} Reconnect the place in Studio, then run `rbx ro --check`");
        }
        if listed("openFailures") || listed("startupHangs") {
            bail!("Studio (pid {pid}) could not open the place. {verdict}");
        }
        if let Some(held) = crate::studio::diagnosis::held_by_prompt_verdict(&diagnosis, pid) {
            bail!("{held}");
        }
        if crate::studio::diagnosis::needs_the_user(&diagnosis) || listed("withoutPlugin") {
            bail!("{verdict}");
        }
        // One that opened its place before connects within seconds or not at all.
        let settled = answers.is_some()
            && started.elapsed().as_secs_f64() >= wait_seconds
            && !crate::studio::diagnosis::is_starting(&diagnosis)
            && crate::studio::diagnosis::has_opened_its_place(pid);
        if settled || Instant::now() >= deadline {
            let waited = started.elapsed().as_secs_f64();
            bail!("Studio (pid {pid}) has not connected within {waited:.0}s. {verdict}");
        }
        note.tell(|| {
            format!(
                "Waiting up to {wait:.0} s for Studio (pid {pid}) to open the place and connect"
            )
        });
        window.tell(pid);
        delay = (delay * 2).clamp(Duration::from_millis(250), Duration::from_secs(1));
    }
}

/// Sends the place a Studio just opened the files it had taken before and was
/// not saved with. The result's note names them.
pub(crate) fn send_lost_work(project: Option<&Path>, opened: &mut Value) {
    if opened["alreadyOpen"] == true || opened["connected"] != true {
        return;
    }
    let sent = daemon_control_request(
        op::PUSH_LOST,
        daemon_project_root(project),
        json!({ "bridgeWaitSeconds": 1.0 }),
        false,
    );
    if let Some(sent) = sent.ok().as_ref().and_then(|sent| sent["note"].as_str()) {
        add_note(opened, sent);
    }
}

/// Adds to what an opened place's answer tells beside the place.
pub(crate) fn add_note(opened: &mut Value, note: &str) {
    opened["note"] = match opened["note"].as_str() {
        Some(said) => json!(format!("{said} {note}")),
        None => json!(note),
    };
}

#[derive(Args)]
pub(crate) struct StudioStatusArgs {
    #[arg(help = "Include Studios bound to other projects", long)]
    all: bool,
    #[command(flatten)]
    bridge: BridgeConnectionArgs,
}

#[derive(Args)]
pub(crate) struct StudioReopenArgs {
    #[arg(
        value_name = "TARGET",
        help = "Place file, PLACE_ID or UNIVERSE_ID:PLACE_ID. Without it, the --place id or file, else Live Sync's place, the project's bound ids, the place last opened or closed, Live Sync's paired file, then the project's place file"
    )]
    pub(crate) file: Option<PathBuf>,
    #[arg(help = "Report what would open and why without launching", long)]
    pub(crate) check: bool,
    #[arg(
        help = "Return right after the launch instead of waiting for the place to connect",
        long
    )]
    no_wait: bool,
    #[command(flatten)]
    bridge: BridgeConnectionArgs,
}

#[derive(Args)]
pub(crate) struct StudioSaveArgs {
    #[arg(
        help = "Save only this Studio process ID (`rbx cs` lists them)",
        long,
        value_name = "PID"
    )]
    pid: Option<u32>,
    #[arg(
        help = "Title of this save in the version history of a place on Roblox",
        long,
        value_name = "TEXT"
    )]
    note: Option<String>,
    #[command(flatten)]
    bridge: BridgeConnectionArgs,
}

#[derive(Args)]
pub(crate) struct StudioCloseArgs {
    #[arg(
        help = "Save a local place file, then close",
        long,
        conflicts_with = "terminate"
    )]
    save: bool,
    #[arg(
        help = "Close without saving (unsaved local edits are lost)",
        long,
        conflicts_with = "save"
    )]
    terminate: bool,
    #[arg(
        help = "Close only this Studio process ID (safe when several Studios are open; works for unconnected start-page windows with --terminate)",
        long,
        value_name = "PID"
    )]
    pid: Option<u32>,
    #[command(flatten)]
    bridge: BridgeConnectionArgs,
}

#[derive(Args)]
pub(crate) struct MultiEditArgs {
    #[arg(help = "Script file, or the path of a script in Studio")]
    file: String,
    // The first pair is two values of their own: clap lets a single value
    // start with a hyphen (a Luau comment) and still reads the options after
    // it, which it cannot do for a value list.
    #[arg(
        value_name = "OLD",
        allow_hyphen_values = true,
        help = "Text to find; it must occur once unless --all is given"
    )]
    old: String,
    #[arg(
        value_name = "NEW",
        allow_hyphen_values = true,
        help = "Text to put there"
    )]
    new: String,
    #[arg(help = "More replacements", value_names = ["OLD", "NEW"], num_args = 0..)]
    more: Vec<String>,
    #[arg(short, long, help = "Replace every occurrence")]
    all: bool,
    #[arg(
        short,
        long,
        help = "Create the script as this class; OLD is empty then"
    )]
    class: Option<String>,
    #[command(flatten)]
    bridge: BridgeConnectionArgs,
}

#[derive(Args)]
pub(crate) struct InputArgs {
    #[arg(
        long,
        value_name = "SECONDS",
        help = "Sample render frames before and after the first input (0.25 to 10 seconds per phase)"
    )]
    profile: Option<f64>,
    #[arg(
        long,
        value_name = "0,100,250,600",
        help = "Record input and return a contact sheet at the requested offsets"
    )]
    frames_ms: Option<String>,
    #[arg(
        long,
        value_name = "X,Y,WIDTH,HEIGHT",
        help = "Show only this part of the frames, as large as fits: in pixels, in those of a smaller copy (100,50,300,200@1148), or as shares (0.25,0,0.5,1)"
    )]
    crop: Option<String>,
    #[arg(
        long,
        value_name = "FILE.png",
        help = "Capture the client if input fails; pass FILE.png only to keep it"
    )]
    failure_shot: Option<Option<PathBuf>>,
    #[arg(short = 'p', long, help = "Play client by name or number")]
    player: Option<String>,
    #[arg(
        help = "After the actions, evaluate this Luau expression (or chunk) on the same client and return it as result; when they end with a hold, while the key is still down",
        long,
        value_name = "LUAU",
        allow_hyphen_values = true
    )]
    pub(crate) result: Option<String>,
    #[arg(
        help = "While the actions run, read this expression on the same client every frame: its values over time, the highest, the lowest and the end, beside the first run of the same call. Give a table for several, or repeat it",
        long,
        value_name = "LUAU",
        allow_hyphen_values = true
    )]
    sample: Vec<String>,
    #[arg(
        help = "After the actions, screenshot the same client and return it as shot; pass FILE.png only to keep it",
        long,
        value_name = "FILE.png"
    )]
    shot: Option<Option<PathBuf>>,
    #[command(flatten)]
    view: CameraArgs,
    #[command(flatten)]
    screen: ScreenReadArgs,
    #[arg(
        required_unless_present_any = ["result", "shot", "read"],
        trailing_var_arg = true,
        allow_hyphen_values = true,
        help = "Actions in order, listed below"
    )]
    actions: Vec<String>,
    #[command(flatten)]
    bridge: BridgeConnectionArgs,
}

#[derive(Args)]
pub(crate) struct PlaceAddArgs {
    #[arg(help = "Roblox place id; 0 for a place that is not published")]
    place_id: i64,
    #[arg(help = "Place name")]
    name: String,
    #[arg(help = "Roblox game (universe) id", long)]
    game_id: Option<i64>,
    #[arg(
        help = "What --place and the folder call it [default: from NAME]",
        long
    )]
    alias: Option<String>,
    #[arg(
        help = "Folder of the place [default: places/ALIAS]",
        id = "place_root",
        long = "root"
    )]
    root: Option<PathBuf>,
}

#[derive(Args)]
pub(crate) struct PlaceRenameArgs {
    #[arg(help = "Roblox place id")]
    place_id: i64,
    #[arg(help = "New alias of the place with that id, or the alias of a place that gets the id")]
    alias: String,
}

#[derive(Args)]
pub(crate) struct PlaceReorderArgs {
    #[arg(help = "Every published place id, in the new order", required = true, num_args = 1..)]
    place_ids: Vec<i64>,
}

#[derive(Args)]
pub(crate) struct ImageUploadArgs {
    #[command(flatten)]
    batch: cloud::assets::BatchOptions,
    #[arg(required_unless_present_any=["manifest","audit","clean","replace","verify"], num_args = 1.., value_name = "FILE", help = "Pictures, sounds and models from the project folder, or pictures from the web")]
    images: Vec<String>,
    #[arg(
        long,
        value_name = "ID",
        help = "Upload for this user [default: who is signed in to Studio]"
    )]
    user: Option<u64>,
    #[arg(
        long,
        value_name = "ID",
        conflicts_with = "user",
        help = "Upload for this group"
    )]
    group: Option<u64>,
    #[arg(long, help = "Name at Roblox [default: the file's name]")]
    name: Option<String>,
    #[arg(long, default_value = "", help = "Description at Roblox")]
    description: String,
    #[arg(
        long,
        value_name = "ENV",
        default_value = "ROBLOX_API_KEY",
        help = "Environment variable with the API key"
    )]
    key_env: String,
    #[arg(
        long,
        value_name = "ENV",
        help = "Environment variable with an OAuth token to use instead of a key"
    )]
    oauth_env: Option<String>,
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = 30.0,
        help = "Seconds to wait for Roblox to finish the assets"
    )]
    upload_wait_seconds: f64,
    #[arg(
        long,
        help = "Upload with an API key only, never under the Studio login"
    )]
    open_cloud: bool,
    #[arg(
        long,
        conflicts_with_all = ["open_cloud", "oauth_env"],
        help = "Upload under the Studio login, also when a key is stored"
    )]
    login: bool,
    #[command(flatten)]
    bridge: BridgeConnectionArgs,
}

pub(crate) fn daemon_result(
    operation: u16,
    project: Option<&Path>,
    mut parameters: Value,
    reviewed: bool,
    bridge: Option<&BridgeConnectionArgs>,
) -> Result<Value> {
    let project = daemon_project_root(project);
    if let Some(bridge) = bridge {
        let object = parameters
            .as_object_mut()
            .context("Command parameters must be an object")?;
        object.insert("bridgeWaitSeconds".to_string(), json!(bridge.wait_seconds));
        object.insert("bridgePorts".to_string(), json!(bridge.ports));
    }
    daemon_control_request(operation, project, parameters, reviewed)
}

pub(super) fn run_daemon(
    operation: u16,
    project: Option<&Path>,
    parameters: Value,
    reviewed: bool,
    bridge: Option<&BridgeConnectionArgs>,
) -> Result<()> {
    let result = daemon_result(operation, project, parameters, reviewed, bridge)?;
    app::output::print_json_output(&result, false)
}

pub(crate) fn studio_status(args: StudioStatusArgs, project: Option<&Path>) -> Result<()> {
    let deadline = STATUS_DEADLINE.max(client::status_response_limit(args.bridge.wait_seconds));
    let project = project.map(Path::to_path_buf);
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let _ = sender.send(studio_status_result(&args, project.as_deref()));
    });
    let mut result = match receiver.recv_timeout(deadline) {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => Err(client::daemon_busy_error(deadline, "studio-status")),
        Err(RecvTimeoutError::Disconnected) => Err(anyhow!("rbx status stopped without a result")),
    }?;
    shorten_status(&mut result);
    if let Some(map) = result.as_object_mut()
        && let Some(version) = app::update::cached_available_update()
    {
        map.insert("updateAvailable".to_string(), json!(version));
    }
    app::output::print_json_output(&result, false)
}

fn shorten_status(result: &mut Value) {
    if !app::output::compact_text_output() {
        return;
    }
    // Only the listing of every Studio still carries `studios`.
    if result.get("studios").is_some() {
        *result = crate::studio::automation::connected_clients_output(result);
    } else {
        trim_status_text(result);
    }
    summarize_native_operations(result);
}

/// Text mode drops what a status repeats or leaves at zero: the top-level
/// `teamCreate` that `persistence` and the Edit client's record state, the
/// `placeVersion` of a place that was never published, a Live Sync `pending`
/// count of zero, and for one Studio the ids of its runtimes with the
/// `selected` one.
fn trim_status_text(result: &mut Value) {
    let Some(map) = result.as_object_mut() else {
        return;
    };
    if let Some(clients) = map.get_mut("clients").and_then(Value::as_array_mut)
        && crate::studio::automation::compact_one_studio_clients(clients)
    {
        map.remove("selected");
    }
    if map.contains_key("persistence") {
        map.remove("teamCreate");
    }
    if map.get("placeVersion").and_then(Value::as_i64) == Some(0) {
        map.remove("placeVersion");
    }
    if let Some(live) = map.get_mut("liveSync").and_then(Value::as_object_mut)
        && live.get("pending").and_then(Value::as_u64) == Some(0)
    {
        live.remove("pending");
    }
}

/// Text mode reports the native probe as verdict counts; which operations
/// fall back and the per-operation readings (addresses, RVAs) stay in json
/// mode and `rbx native-probe`.
fn summarize_native_operations(result: &mut Value) {
    let Some(report) = result
        .as_object_mut()
        .and_then(|map| map.remove("nativeOperations"))
    else {
        return;
    };
    let Some(operations) = report.get("operations").and_then(Value::as_array) else {
        return;
    };
    let mut counts = serde_json::Map::new();
    for operation in operations {
        let verdict = operation["verdict"].as_str().unwrap_or("unknown");
        let count = counts.entry(verdict.to_string()).or_insert(json!(0));
        *count = json!(count.as_u64().unwrap_or(0) + 1);
    }
    result["native"] = Value::Object(counts);
}

fn studio_status_result(args: &StudioStatusArgs, project: Option<&Path>) -> Result<Value> {
    if args.all {
        return daemon_result(op::STUDIOS, None, json!({}), false, Some(&args.bridge));
    }
    match daemon_result(
        op::STUDIO_STATUS,
        project,
        json!({ "all": false }),
        false,
        Some(&args.bridge),
    ) {
        Ok(mut result) => {
            if let Some(map) = result.as_object_mut() {
                map.remove("studios");
                map.remove("studioState");
                let text = !app::output::global_json_output();
                if text {
                    map.remove("availableDataModels");
                }
                // A runtime id only selects between several Studios.
                let single = map
                    .get("clients")
                    .and_then(Value::as_array)
                    .is_some_and(|clients| clients.len() == 1);
                if single && text {
                    map.remove("selected");
                }
                for client in map
                    .get_mut("clients")
                    .and_then(Value::as_array_mut)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_object_mut)
                {
                    client.remove("bridgeVersion");
                    client.remove("bridgeBuildUnix");
                    client.remove("channels");
                    client.remove("ports");
                    if text {
                        for key in ["gameId", "placeId"] {
                            if client.get(key).and_then(Value::as_i64) == Some(0) {
                                client.remove(key);
                            }
                        }
                    }
                    if single {
                        client.remove("runtimeId");
                    }
                }
                // The verdict is the sentence a reader acts on; the process
                // and plugin details behind it stay in json mode and `rbx dr`.
                if text
                    && let Some(verdict) = map
                        .get("diagnosis")
                        .and_then(|diagnosis| diagnosis.get("verdict"))
                        .cloned()
                {
                    map.insert("diagnosis".to_string(), json!({ "verdict": verdict }));
                }
            }
            app::output::strip_empty(&mut result);
            Ok(result)
        }
        Err(error)
            if error
                .to_string()
                .contains("More than one Studio runtime matches this project") =>
        {
            daemon_result(op::STUDIOS, None, json!({}), false, Some(&args.bridge))
        }
        Err(error) => Err(error),
    }
}

pub(crate) fn studio_reopen(args: StudioReopenArgs, project: Option<&Path>) -> Result<()> {
    let parameters = reopen_parameters(args.file.as_deref(), project, args.check)?;
    if args.check {
        let result = reopen_check(project, parameters)?;
        return app::output::emit_global_output(&result, &open_check_text(&result));
    }
    let mut result = daemon_result(
        op::STUDIO_OPEN,
        project,
        parameters,
        true,
        Some(&args.bridge),
    )?;
    has_the_window(&result)?;
    if !args.no_wait {
        wait_for_launched_studio(project, &mut result, args.bridge.wait_seconds)?;
        send_lost_work(project, &mut result);
    }
    app::output::emit_global_output(&result, &opened_text(&result))
}

/// What `ro --check` answers: a running daemon's answer, else what `ro`
/// would open with no Studio connected, read from the project's files. It
/// never starts a daemon.
pub(crate) fn reopen_check(project: Option<&Path>, parameters: Value) -> Result<Value> {
    reopen_check_with(
        project,
        parameters,
        &mut crate::automation::lookup_universe_for_place,
    )
}

pub(crate) fn reopen_check_with(
    project: Option<&Path>,
    parameters: Value,
    lookup: &mut dyn FnMut(i64) -> Result<i64>,
) -> Result<Value> {
    let root = daemon_project_root(project).unwrap_or(Path::new("."));
    match crate::daemon::try_scoped_daemon_control_request(
        op::STUDIO_OPEN,
        root,
        parameters.clone(),
    )? {
        Some(answer) => Ok(answer),
        None => crate::automation::runtime::offline_open_check_with(project, &parameters, lookup),
    }
}

/// What `ro` asks the daemon to open: the given file or place, else the pin.
/// The pin goes along with a given target, so the bind never takes the
/// project's ids from it; the persistent pin names what later commands in
/// this environment still carry.
pub(super) fn reopen_parameters(
    target: Option<&Path>,
    project: Option<&Path>,
    check: bool,
) -> Result<Value> {
    let mut parameters = json!({
        "pin": place_pin(project),
        "check": check,
        "persistentPin": crate::app::context::persistent_place_selector(),
    });
    if let Some(target) = target {
        match crate::automation::published_argument(target, target.is_file())? {
            Some(_) => parameters["place"] = json!(target.to_string_lossy()),
            None => parameters["file"] = json!(place_file_path(target)),
        }
    }
    if let Some(studio) = Kind::asked() {
        parameters["studio"] = json!(studio);
    }
    Ok(parameters)
}

/// The published place or existing place file the place pin (`--place`,
/// RENIUM_PLACE or the stored setting) names for `so` and `ro`. Anything
/// else, a place the experience configures included, selects as before and
/// pins nothing here.
pub(crate) fn place_pin(project: Option<&Path>) -> Option<String> {
    let selector = crate::studio::target::place_filter()?;
    let selector = selector.trim();
    if crate::automation::published_place(selector).is_some() {
        let start = project.unwrap_or(Path::new("."));
        let configured = crate::project::experience::configures_place(start, selector);
        return (!configured).then(|| selector.to_string());
    }
    let lower = selector.to_ascii_lowercase();
    let file = place_file_path(Path::new(selector));
    ((lower.ends_with(".rbxl") || lower.ends_with(".rbxlx")) && file.is_file())
        .then(|| file.display().to_string())
}

/// What an open target names: its file, its place, or a place built from the
/// project.
pub(crate) fn target_name(target: &Value) -> String {
    match (target["file"].as_str(), target["placeId"].as_i64()) {
        (Some(file), _) => file.to_string(),
        (None, Some(place)) => format!("place {place} of universe {}", target["gameId"]),
        (None, None) => "a place built from the project".to_string(),
    }
}

/// Refuses the answer that a place is open already where a window was asked for
/// and it has none.
pub(crate) fn has_the_window(result: &Value) -> Result<()> {
    use crate::studio::renium::Kind;
    let is_hidden = result["alreadyOpen"] == true
        && Kind::asked() == Some(Kind::Usual)
        && Kind::that_opened(result) == Kind::Headless;
    anyhow::ensure!(
        !is_hidden,
        "The place is open in Studio without a window. `rbx sx --save` closes it and keeps its changes, `--terminate` drops them; then this command opens it in a window"
    );
    Ok(())
}

/// What a command that opened a place answers.
pub(crate) fn opened_text(result: &Value) -> String {
    use crate::studio::renium::Kind;
    let file = match result["file"].as_str() {
        Some(file) => file.to_string(),
        None => target_name(result.get("target").unwrap_or(result)),
    };
    let text = if result["alreadyOpen"] == true {
        format!("Studio already has {file} open")
    } else {
        let studio = match Kind::named(result) {
            Some(Kind::Headless) => "Studio without a window",
            Some(Kind::Renium) => "Renium Studio",
            _ => "Studio",
        };
        format!("Opened {file} in {studio}")
    };
    match result["note"].as_str() {
        Some(note) => format!("{text}\n{note}"),
        None => text,
    }
}

fn open_check_text(result: &Value) -> String {
    let named = target_name(&result["target"]);
    let reason = result["reason"].as_str().unwrap_or_default();
    format!("Would open {named} ({reason}){}", open_status_line(result))
}

pub(crate) fn open_status_line(answer: &Value) -> &'static str {
    if answer["connected"] == true {
        "\nAlready open and connected."
    } else if answer["alreadyOpen"] == true {
        "\nStudio is open or starting. It is not connected yet. Check `rbx status`."
    } else if answer["daemon"] == false {
        "\nNo matching Studio detected. No daemon is running."
    } else {
        "\nNo matching Studio detected or connected."
    }
}

pub(crate) fn studio_save(args: StudioSaveArgs, project: Option<&Path>) -> Result<()> {
    run_daemon(
        op::STUDIO_SAVE,
        project,
        json!({ "pid": args.pid, "note": args.note }),
        true,
        Some(&args.bridge),
    )
}

pub(crate) fn studio_close(args: StudioCloseArgs, project: Option<&Path>) -> Result<()> {
    let local_action = match (args.save, args.terminate) {
        (true, false) => Some("saveAndClose"),
        (false, true) => Some("terminate"),
        _ => None,
    };
    let mut parameters = json!({ "localAction": local_action });
    if let Some(pid) = args.pid {
        parameters["pid"] = json!(pid);
    }
    run_daemon(
        op::STUDIO_CLOSE,
        project,
        parameters,
        true,
        Some(&args.bridge),
    )
    .or_else(|error| match args.save || args.pid.is_some() {
        true => Err(error),
        false => super::presence::end_tests_left(project, error),
    })
}

pub(crate) fn multi_edit(args: MultiEditArgs, project: Option<&Path>) -> Result<()> {
    let (more, remainder) = args.more.as_chunks::<2>();
    if !remainder.is_empty() {
        bail!("Each OLD value needs a following NEW value");
    }
    let first = [args.old, args.new];
    let pairs: Vec<&[String; 2]> = std::iter::once(&first).chain(more).collect();
    let edits = pairs
        .iter()
        .map(|pair| {
            json!({
                "oldString": pair[0],
                "newString": pair[1],
                "replaceAll": args.all,
            })
        })
        .collect::<Vec<_>>();
    // The guide's form names the project file; Studio edits the instance it
    // maps to, and the file gets the same replacements so both sides agree
    // whether or not Live Sync is running.
    let creates = args.class.is_some();
    let file = script_file_for_multi_edit(&args.file, project, creates)?;
    let target = match &file {
        Some((_, instance_path)) => instance_path.clone(),
        None => args.file.clone(),
    };
    let mut result = daemon_result(
        op::MULTI_EDIT,
        project,
        json!({
            "filePath": target,
            "className": args.class,
            "edits": edits,
        }),
        false,
        Some(&args.bridge),
    )?;
    // The path, name and class of an existing script repeat the request.
    if args.class.is_none()
        && app::output::compact_text_output()
        && let Some(map) = result.as_object_mut()
    {
        for key in ["className", "name", "path"] {
            map.remove(key);
        }
    }
    app::output::print_json_output(&result, false)?;
    if let Some((path, _)) = file {
        let root = config::load_project(project, None)?.root;
        let _editing = crate::system::project_access::edit_scripts(&root)?;
        let mut source = std::fs::read_to_string(&path)
            .with_context(|| format!("Failed to read {}", path.display()))?;
        for pair in pairs {
            source = if args.all {
                source.replace(&pair[0], &pair[1])
            } else {
                source.replacen(&pair[0], &pair[1], 1)
            };
        }
        crate::bytecode::apply_file_mutations(&[(path, source.into_bytes())].into(), &[])?;
    }
    Ok(())
}

/// A project script file named on the command line, with the Studio instance
/// path the sourcemap maps it to; `None` when the argument is an instance path,
/// or a new script to create.
fn script_file_for_multi_edit(
    argument: &str,
    project: Option<&Path>,
    creates: bool,
) -> Result<Option<(PathBuf, String)>> {
    let mut candidate = PathBuf::from(argument);
    let is_file = candidate.is_file();
    if !is_file && (creates || !has_script_extension(&candidate)) {
        return Ok(None);
    }
    let loaded = config::load_project(project, None)?;
    let source = loaded.root.join(&loaded.project.source_root);
    let mapping = ScriptMapping::new(&loaded.root, &source);
    let told = |failure: Failure| anyhow!(failure.0.m);
    if !is_file {
        candidate = resolve_read_target(&mapping, argument).map_err(told)?;
    }
    let absolute = std::fs::canonicalize(&candidate).unwrap_or(candidate);
    let Some(instance_path) = mapping.instance_path(&absolute).map_err(told)? else {
        bail!(
            "{argument} is not a script the project maps to an instance; pass the instance path (ServerScriptService.Main) or -c CLASS to create a new script"
        );
    };
    Ok(Some((absolute, instance_path)))
}

fn target(value: &str) -> Result<Map<String, Value>> {
    if let Some(point) = point(value) {
        return Ok(point);
    }
    if value.contains(',') && value.starts_with(|c: char| c.is_ascii_digit() || c == '-') {
        bail!(
            "'{value}' is no point; write X,Y in whole pixels, with @WIDTH for one read off a picture that wide (640,300@1391)"
        );
    }
    Ok(Map::from_iter([("path".to_string(), json!(value))]))
}

fn action(name: &str) -> &'static str {
    match name {
        "kd" | "key-down" => "key-down",
        "ku" | "key-up" => "key-up",
        "key" | "kp" | "key-press" => "key-press",
        "text" | "type" => "text",
        "move" | "hover" => "move",
        "down" | "mouse-down" => "mouse-down",
        "up" | "mouse-up" => "mouse-up",
        "right-down" => "mouse-down",
        "right-up" => "mouse-up",
        "click" | "tap" | "click-if-visible" => "click",
        "right" | "right-click" => "click",
        "drag" | "right-drag" => "drag",
        "scroll-up" | "su" => "scroll-up",
        "scroll-down" | "sd" => "scroll-down",
        "wait" | "sleep" | "pause" => "wait",
        "wait-for" | "wf" | "wait-gone" | "wait-clickable" | "wait-any" => "wait-for",
        "hold" => "hold",
        "stick" => "stick",
        "trigger" => "trigger",
        "dismiss" => "dismiss",
        "press" => "press",
        "touch" | "touch-down" => "touch",
        "touch-move" => "touch-move",
        "touch-up" => "touch-up",
        "pinch" => "pinch",
        "go" | "walk" | "goto" => "go",
        "look" | "face" => "look",
        _ => "",
    }
}

fn axis_pair(value: &str) -> Result<(f32, f32)> {
    let (x, y) = value
        .split_once(',')
        .with_context(|| format!("stick takes an X,Y pair such as 0.5,-1, not '{value}'"))?;
    let x: f32 = x
        .trim()
        .parse()
        .with_context(|| format!("stick X coordinate must be a number, not '{value}'"))?;
    let y: f32 = y
        .trim()
        .parse()
        .with_context(|| format!("stick Y coordinate must be a number, not '{value}'"))?;
    Ok((x, y))
}

fn trigger_value(value: &str) -> Result<f32> {
    value
        .trim()
        .parse()
        .with_context(|| format!("trigger takes a value between 0 and 1, not '{value}'"))
}

/// `X,Y` on the client's screen, or `X,Y@WIDTH` on a picture of it that wide.
fn point(value: &str) -> Option<Map<String, Value>> {
    let (at, width) = match value.split_once('@') {
        Some((at, width)) => (at, Some(width.trim().parse::<u32>().ok()?)),
        None => (value, None),
    };
    let (x, y) = at.split_once(',')?;
    let mut result = Map::new();
    result.insert("x".to_string(), json!(x.trim().parse::<i32>().ok()?));
    result.insert("y".to_string(), json!(y.trim().parse::<i32>().ok()?));
    if let Some(width) = width.filter(|width| *width > 0) {
        result.insert("ofWidth".to_string(), json!(width));
    }
    Some(result)
}

/// Two fingers that go down `from` pixels apart around `place`, end `to`
/// apart and are lifted.
fn pinch(place: &str, from: i32, to: i32, ms: Option<u64>) -> Result<Vec<Value>> {
    let mut actions = [Vec::new(), Vec::new(), Vec::new()];
    for (finger, side) in [(9, -1), (10, 1)] {
        let mut down = Value::Object(target(place)?);
        down["action"] = json!("touch");
        down["finger"] = json!(finger);
        down["byX"] = json!(side * from / 2);
        down["byY"] = json!(0);
        let way = side * (to - from) / 2;
        actions[0].push(down);
        actions[1].push(
            json!({ "action": "touch-move", "finger": finger, "byX": way, "byY": 0, "ms": ms }),
        );
        actions[2].push(json!({ "action": "touch-up", "finger": finger }));
    }
    Ok(actions.concat())
}

/// Milliseconds from `300`, `300ms`, `0.3s` or `1.5`; bare fractions are seconds.
fn wait_milliseconds(value: &str) -> Result<u64> {
    let text = value.trim().to_ascii_lowercase();
    let (number, unit) = if let Some(stripped) = text.strip_suffix("ms") {
        (stripped, "ms")
    } else if let Some(stripped) = text.strip_suffix('s') {
        (stripped, "s")
    } else {
        (text.as_str(), "")
    };
    let number: f64 = number.trim().parse().with_context(|| {
        format!("wait takes a duration such as 300, 300ms or 0.3s, not '{value}'")
    })?;
    if !number.is_finite() || number < 0.0 {
        bail!("wait takes a non-negative duration, not '{value}'");
    }
    let milliseconds = match unit {
        "ms" => number,
        "s" => number * 1000.0,
        _ if number.fract() != 0.0 => number * 1000.0,
        _ => number,
    };
    Ok(milliseconds.round() as u64)
}

fn gui_wait_milliseconds(token: &str) -> Option<u64> {
    match token.trim().parse::<f64>() {
        Ok(n) if n.is_finite() && n >= 0. => {
            Some(if n <= 60. { n * 1000. } else { n }.round() as u64)
        }
        _ => wait_milliseconds(token).ok(),
    }
}

/// The duration that may follow an action's arguments.
fn duration_at(tokens: &[String], index: usize) -> Option<u64> {
    let token = tokens.get(index).filter(|token| action(token).is_empty())?;
    wait_milliseconds(token).ok()
}

/// The time a key is held in `key W 2s`: a number needs its unit or three
/// digits, for a small one may be a count.
fn held_for(token: &str) -> Option<u64> {
    let plain = token.parse::<f64>().is_ok_and(|number| number < 100.);
    wait_milliseconds(token).ok().filter(|_| !plain)
}

fn unknown_action(command: &str, next: Option<&String>) -> anyhow::Error {
    if let Some((head, _)) = command.split_once(char::is_whitespace)
        && !action(head).is_empty()
    {
        return anyhow::anyhow!(
            "Unknown input action '{command}' (pass each verb and argument as separate tokens, e.g. [\"{head}\", \"...\"])"
        );
    }
    let option = match command {
        "sc" | "screenshot" => "shot",
        other => other,
    };
    if matches!(
        option,
        "shot"
            | "result"
            | "read"
            | "no-settle"
            | "failure-shot"
            | "frames-ms"
            | "profile"
            | "sample"
            | "look-at"
            | "from"
            | "no-ui"
            | "player"
    ) {
        let value = next.map_or("VALUE", String::as_str);
        return anyhow::anyhow!(
            "'{command}' is an option of inp, not an action, so nothing was sent. Write `--{option} {value}`; --shot, --result and --read run once, after the last action"
        );
    }
    anyhow::anyhow!(
        "Unknown input action '{command}'. Valid actions: click, click-if-visible, right-click, move (hover), down, up, right-down, right-up, drag, right-drag, scroll-up, scroll-down, key, key-down (kd), key-up (ku), hold, text, wait, wait-for, wait-gone, wait-clickable, press, dismiss, touch, touch-move, touch-up, pinch, stick, trigger, go, look"
    )
}

fn needed_by(kind: &str) -> &'static str {
    match kind {
        "key-down" | "key-up" | "key-press" | "hold" => "a key such as W",
        "text" => "the text to type",
        "wait" => "a duration such as 300ms",
        "wait-for" => "a GUI path such as MainMenu.PlayBtn",
        "press" => "a button's label or X,Y",
        "stick" => "L or R and X,Y",
        "trigger" => "L2 or R2 and a value in 0..1",
        "drag" => "a start and an end, each a path or X,Y",
        "touch" => "the number of a finger and a path or X,Y, e.g. touch 1 200,600",
        "touch-move" => {
            "the number of a finger and a path, X,Y or +X,+Y from where it is, e.g. touch-move 1 +0,-80 500"
        }
        "touch-up" => "the number of a finger, e.g. touch-up 1",
        "go" => "a part, model or X,Y,Z to walk to, e.g. go Workspace.Shop.Door",
        "look" => "a part, model, GUI in the world or X,Y,Z, e.g. look Workspace.Shop.Sign",
        "pinch" => {
            "a path or X,Y and the pixels between the fingers before and after, e.g. pinch 600,300 100 300"
        }
        "mouse-down" | "mouse-up" => "a GUI path, a Workspace path, X,Y or a key",
        _ => "a GUI path, a Workspace path or X,Y",
    }
}

/// A drag, and how many of `arguments` it took.
fn drag_action(command: &str, arguments: &[String]) -> Result<(Value, usize)> {
    let [start, end, ..] = arguments else {
        bail!("drag needs a start and an end, e.g. drag Slider.Knob 315,430");
    };
    if !end.contains(',') && wait_milliseconds(end).is_ok() {
        bail!(
            "drag needs a start and an end before its duration, e.g. drag Slider.Knob 315,430 {end}"
        );
    }
    let mut entry = Map::new();
    entry.insert("action".to_string(), json!("drag"));
    entry.extend(target(start)?);
    for (key, end_value) in target(end)? {
        let name = match key.as_str() {
            "path" => "toPath",
            "x" => "toX",
            "ofWidth" => "toOfWidth",
            _ => "toY",
        };
        entry.insert(name.to_string(), end_value);
    }
    if command == "right-drag" {
        entry.insert("button".to_string(), json!("right"));
    }
    let ms = duration_at(arguments, 2);
    if let Some(ms) = ms {
        entry.insert("ms".to_string(), json!(ms));
    }
    Ok((Value::Object(entry), 2 + usize::from(ms.is_some())))
}

/// The actions of one finger or a pinch, and how many of `arguments` they took.
fn finger_actions(command: &str, kind: &str, arguments: &[String]) -> Result<(Vec<Value>, usize)> {
    let argument = |at: usize| {
        let needs = || format!("Input action '{command}' needs {}", needed_by(kind));
        arguments.get(at).with_context(needs)
    };
    let number = |at: usize| {
        let number = argument(at)?.parse::<i32>();
        number.with_context(|| format!("Input action '{command}' needs {}", needed_by(kind)))
    };
    let taken = match kind {
        "touch-up" => 1,
        "pinch" => 3,
        _ => 2,
    };
    let ms = duration_at(arguments, taken).filter(|_| matches!(kind, "touch-move" | "pinch"));
    let all = taken + usize::from(ms.is_some());
    if kind == "pinch" {
        return Ok((pinch(argument(0)?, number(1)?, number(2)?, ms)?, all));
    }
    let mut entry = json!({ "action": kind, "finger": number(0)?, "ms": ms });
    if kind != "touch-up" {
        let place = argument(1)?;
        let from_finger = place.starts_with(['+', '-']);
        for (key, side) in target(place)? {
            let key = match key.as_str() {
                "x" if from_finger => "byX",
                "y" if from_finger => "byY",
                other => other,
            };
            entry[key] = side;
        }
    }
    Ok((vec![entry], all))
}

/// Whether an action that can go without a target has none.
fn stands_alone(kind: &str, next: Option<&String>) -> bool {
    match kind {
        "dismiss" => next.is_none_or(|next| point(next).is_none()),
        "mouse-up" => next.is_none_or(|next| !action(next).is_empty()),
        _ => false,
    }
}

pub(crate) fn input_actions(tokens: &[String]) -> Result<Vec<Value>> {
    let mut actions = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        let command = tokens[index].as_str();
        let kind = action(command);
        if kind.is_empty() {
            return Err(unknown_action(command, tokens.get(index + 1)));
        }
        let next = tokens.get(index + 1);
        if stands_alone(kind, next) {
            let mut entry = json!({ "action": kind });
            if command == "right-up" {
                entry["button"] = json!("right");
            }
            actions.push(entry);
            index += 1;
            continue;
        }
        let value =
            next.with_context(|| format!("Input action '{command}' needs {}", needed_by(kind)))?;
        let held = match kind {
            "hold" => {
                let duration = tokens
                    .get(index + 2)
                    .with_context(|| "hold needs a key and a duration, e.g. hold W 3000")?;
                Some(wait_milliseconds(duration)?)
            }
            "key-press" => tokens.get(index + 2).and_then(|token| held_for(token)),
            _ => None,
        };
        if let Some(ms) = held {
            actions.push(json!({ "action": "key-down", "key": value }));
            actions.push(json!({ "action": "wait", "ms": ms }));
            actions.push(json!({ "action": "key-up", "key": value }));
            index += 3;
            continue;
        }
        if kind == "stick" {
            let coords = tokens
                .get(index + 2)
                .with_context(|| "stick needs L|R and X,Y, e.g. stick L 0.5,-1")?;
            crate::studio::input::resolve_gamepad_stick(value)?;
            let (x, y) = axis_pair(coords)?;
            actions.push(json!({ "action": "stick", "stick": value, "axisX": x, "axisY": y }));
            index += 3;
            continue;
        }
        if kind == "trigger" {
            let amount = tokens
                .get(index + 2)
                .with_context(|| "trigger needs L2|R2 and a value in 0..1, e.g. trigger R2 0.7")?;
            crate::studio::input::resolve_gamepad_trigger(value)?;
            let parsed = trigger_value(amount)?;
            actions.push(json!({ "action": "trigger", "trigger": value, "value": parsed }));
            index += 3;
            continue;
        }
        if kind == "drag" {
            let (drag, taken) = drag_action(command, &tokens[index + 1..])?;
            actions.push(drag);
            index += 1 + taken;
            continue;
        }
        if matches!(kind, "touch" | "touch-move" | "touch-up" | "pinch") {
            let (fingers, taken) = finger_actions(command, kind, &tokens[index + 1..])?;
            actions.extend(fingers);
            index += 1 + taken;
            continue;
        }
        if matches!(kind, "go" | "look") {
            let ms = duration_at(tokens, index + 2).filter(|_| kind == "go");
            actions.push(json!({ "action": kind, "path": value, "ms": ms }));
            index += 2 + usize::from(ms.is_some());
            continue;
        }
        if kind == "wait-for" {
            if point(value).is_some() {
                bail!(
                    "wait-for takes a GUI path such as MainMenu.PlayBtn, not coordinates '{value}'"
                );
            }
            let condition = if command == "wait-gone" {
                value
                    .split('|')
                    .map(|path| format!("not {}", path.trim()))
                    .collect::<Vec<_>>()
                    .join(" and ")
            } else {
                value.clone()
            };
            let mut entry = Map::new();
            entry.insert("action".to_string(), json!(kind));
            entry.insert("path".to_string(), json!(condition));
            index += 2;
            if command == "wait-clickable" {
                entry.insert("actionable".into(), json!(true));
            }
            let ms = if let Some(parsed) = tokens
                .get(index)
                .filter(|token| action(token).is_empty())
                .and_then(|token| gui_wait_milliseconds(token))
            {
                let token = &tokens[index];
                if parsed > 60_000 {
                    entry.insert(
                        "warning".into(),
                        json!(format!("{token} capped at 60000ms")),
                    );
                }
                index += 1;
                parsed
            } else {
                5_000
            };
            entry.insert("ms".to_string(), json!(ms.min(60_000)));
            actions.push(Value::Object(entry));
            continue;
        }
        let mut entry = Map::new();
        entry.insert("action".to_string(), json!(kind));
        if command == "click-if-visible" {
            anyhow::ensure!(
                point(value).is_none(),
                "Use `rbx inp click-if-visible PATH`"
            );
            entry.insert("optional".into(), json!(true));
        }
        let mut consumed = 2usize;
        match kind {
            "key-down" | "key-up" | "key-press" => {
                entry.insert("key".to_string(), json!(value));
            }
            "text" => {
                entry.insert("text".to_string(), json!(value));
            }
            "wait" => {
                entry.insert("ms".to_string(), json!(wait_milliseconds(value)?));
            }
            "press" => match point(value) {
                Some(position) => entry.extend(position),
                None => {
                    entry.insert("text".to_string(), json!(value));
                }
            },
            _ => {
                if matches!(kind, "click" | "move" | "mouse-down" | "mouse-up")
                    && !value.contains(',')
                    && let Ok(x) = value.trim().parse::<i32>()
                    && let Some(y) = tokens
                        .get(index + 2)
                        .and_then(|next| next.trim().parse::<i32>().ok())
                {
                    entry.insert("x".to_string(), json!(x));
                    entry.insert("y".to_string(), json!(y));
                    consumed = 3;
                } else {
                    entry.extend(target(value)?);
                }
            }
        }
        if matches!(command, "right" | "right-click" | "right-down" | "right-up") {
            entry.insert("button".to_string(), json!("right"));
        }
        actions.push(Value::Object(entry));
        index += consumed;
    }
    Ok(actions)
}

/// The `inp` options written after the actions, where clap keeps them as
/// action tokens: `inp -p 1 click Close wait 600 --shot --result 'return 1'`
/// reads the same as the option-first order.
#[derive(Default, PartialEq, Debug)]
struct TrailingInputOptions {
    profile: Option<f64>,
    frames_ms: Option<String>,
    crop: Option<String>,
    failure_shot: Option<Option<PathBuf>>,
    actions: Vec<String>,
    player: Option<String>,
    pub(crate) result: Option<String>,
    sample: Vec<String>,
    view: CameraArgs,
    read: Vec<String>,
    no_settle: bool,
    shot: Option<Option<PathBuf>>,
    place: Option<String>,
    wait_seconds: Option<f64>,
    ports: Option<String>,
    project: Option<PathBuf>,
}

fn lift_trailing_input_options(tokens: &[String]) -> Result<TrailingInputOptions> {
    let mut lifted = TrailingInputOptions::default();
    let mut iter = tokens.iter().peekable();
    while let Some(token) = iter.next() {
        let (flag, inline) = token
            .split_once('=')
            .map_or((token.as_str(), None), |(key, value)| (key, Some(value)));
        if matches!(flag, "--shot" | "--failure-shot") {
            let file = inline
                .or_else(|| {
                    iter.next_if(|next| is_image_file_name(next))
                        .map(String::as_str)
                })
                .map(PathBuf::from);
            if flag == "--shot" {
                lifted.shot = Some(file);
            } else {
                lifted.failure_shot = Some(file);
            }
            continue;
        }
        if flag == "--read" {
            lifted.read.extend(inline.map(str::to_owned));
            while let Some(path) =
                iter.next_if(|next| !next.starts_with('-') && action(next).is_empty())
            {
                lifted.read.push(path.clone());
            }
            continue;
        }
        let mut value = || {
            inline
                .map(str::to_owned)
                .or_else(|| iter.next().cloned())
                .with_context(|| format!("{flag} needs a value"))
        };
        match flag {
            "--frames-ms" => lifted.frames_ms = Some(value()?),
            "--crop" => lifted.crop = Some(value()?),
            "--profile" => {
                lifted.profile = Some(
                    value()?
                        .parse()
                        .context("Use `rbx inp click PATH --profile 1`")?,
                )
            }
            "--result" => lifted.result = Some(value()?),
            "--sample" => lifted.sample.push(value()?),
            "--look-at" => lifted.view.look_at = Some(value()?),
            "--from" => lifted.view.from = Some(value()?),
            "--fov" => {
                lifted.view.fov = Some(value()?.parse().context("--fov takes 1 to 120 degrees")?)
            }
            "--play" => lifted.view.play.push(value()?),
            "--no-ui" => lifted.view.no_ui = true,
            "--lit" => lifted.view.lit = true,
            "--no-settle" => lifted.no_settle = true,
            "--player" | "-p" => lifted.player = Some(value()?),
            "--place" => lifted.place = Some(value()?),
            "--wait-seconds" | "-w" => {
                let raw = value()?;
                let seconds: f64 = raw
                    .parse()
                    .with_context(|| format!("{token} needs a number, not '{raw}'"))?;
                lifted.wait_seconds = Some(seconds);
            }
            "--bridge-ports" | "-P" => lifted.ports = Some(value()?),
            "--project" => lifted.project = Some(PathBuf::from(value()?)),
            _ => lifted.actions.push(token.clone()),
        }
    }
    Ok(lifted)
}

fn frame_offsets(times: &str) -> Result<Vec<u64>> {
    const USAGE: &str = "Use --frames-ms 0,100,250,600 (at most 48 offsets within 60 seconds)";
    let offsets = times
        .split(',')
        .map(|s| s.trim().parse::<u64>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| anyhow::anyhow!(USAGE))?;
    anyhow::ensure!(
        (1..=48).contains(&offsets.len()) && offsets.iter().all(|ms| *ms <= 60_000),
        USAGE
    );
    Ok(offsets)
}

/// The last of the moments `--frames-ms` names, when they and the part are good.
fn check_frames(times: &str, crop: Option<&str>) -> Result<u64> {
    if let Some(crop) = crop {
        shares(crop, (4096, 4096))?;
    }
    Ok(frame_offsets(times)?.into_iter().max().unwrap_or_default())
}

/// Finds what `sc` would refuse before the steps ahead of it run.
pub(crate) fn check_shot(args: &ShotArgs) -> Result<()> {
    match &args.frames_ms {
        Some(times) => check_frames(times, args.crop.as_deref()).map(drop),
        None => Ok(()),
    }
}

/// Records the client or view `what` names while `dispatch` acts on it, which
/// is given the running recording and tells when it began, and shows the
/// moments at `times` after that, or this part of them, in a picture at
/// `output`.
fn record_action(
    (times, crop, output): (&str, Option<&str>, Option<&Path>),
    project: Option<&Path>,
    mut what: Value,
    dispatch: impl FnOnce(&Value) -> Result<Value>,
) -> Result<Value> {
    let offsets = frame_offsets(times)?;
    let last = offsets.iter().max().copied().unwrap_or_default();
    let started = Instant::now();
    let instead = match what["play"].is_null() {
        true => "`rbx inp click PATH shot A.png`",
        false => "`rbx l LUAU` and then `rbx sc --no-settle`",
    };
    what["audio"] = json!(!cfg!(target_os = "macos") && what["play"] != true);
    what["maxSeconds"] = json!(120);
    let recording = daemon_result(op::RECORD_START, project, what, false, None)?;
    let id = recording["recordingId"]
        .as_str()
        .context("Missing recording ID. Run `rbx re`")?;
    let end = |action_ms: Option<u64>| {
        let which = json!({ "recordingId": id, "actionMs": action_ms });
        crate::daemon::try_daemon_control_request(op::RECORD_END, which)
    };
    if let Some(no_video) = recording["note"].as_str() {
        end(None)?;
        let why = no_video.split(';').next().unwrap_or(no_video);
        bail!("Nothing was done: {why}. Take pictures instead, as {instead}");
    }
    let action = Instant::now();
    let mut outcome = dispatch(&recording);
    let sent = (outcome.as_mut().ok())
        .and_then(|result| result.as_object_mut()?.remove("actionUnixMs")?.as_u64());
    if let Some(sent) = sent {
        let elapsed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .saturating_sub(Duration::from_millis(sent));
        thread::sleep(Duration::from_millis(last + 50).saturating_sub(elapsed));
    }
    let ended = Instant::now();
    let start = recording["startedUnixMs"].as_u64();
    let at = sent
        .zip(start)
        .map(|(sent, start)| sent.saturating_sub(start));
    let mut video = end(at)?.context("Recording ended before review. Use `rbx rf FILE`")?;
    let mut result = outcome?;
    for key in [
        "motion",
        "sounds",
        "soundsWrong",
        "frameCapWarning",
        "heard",
        "audioError",
    ] {
        if !video[key].is_null() {
            result[key] = video[key].take();
        }
    }
    if video["audio"] == true {
        result["audio"] = json!(true);
    }
    add_wrong(&mut result, &mut video);
    let file = video["path"]
        .as_str()
        .context("Recording has no path. Check `rbx rf --help`")?;
    let reviewed = Instant::now();
    let at = at.with_context(|| {
        format!("No input was sent. Review the recording with `rbx rf \"{file}\"`")
    })?;
    let sample = crate::cli::ReviewSelection {
        at_ms: offsets.iter().map(|delay| at + delay).collect(),
        crop: crop.map(str::to_owned),
        output: output.map(Path::to_path_buf),
        ..Default::default()
    };
    let mut sheet = match review(&[Path::new(file)], &sample, Tell::Lines(at)) {
        Ok(sheet) => sheet,
        Err(error) => {
            result["framesReviewError"] = json!(format!("{error:#}"));
            result["video"] = json!(file);
            return Ok(result);
        }
    };
    for frame in sheet["frames"].as_array_mut().into_iter().flatten() {
        frame["relativeMs"] = json!(frame["timestampMs"].as_i64().unwrap_or_default() - at as i64);
    }
    if !sheet["jumps"].is_null() {
        result["jumps"] = sheet["jumps"].take();
    }
    sheet["actionMs"] = json!(at);
    sheet["requestedMs"] = json!(offsets);
    sheet["phasesMs"] = json!({"start":action.duration_since(started).as_millis(),"actionsAndCapture":ended.duration_since(action).as_millis(),"encode":reviewed.duration_since(ended).as_millis(),"review":reviewed.elapsed().as_millis()});
    sheet["video"] = json!(file);
    result["framesReview"] = sheet;
    Ok(result)
}

fn add_wrong(result: &mut Value, more: &mut Value) {
    let mut wrong = more["looksWrong"].take();
    if let Some(lines) = wrong.as_array_mut() {
        lines.extend(
            result["looksWrong"]
                .as_array()
                .into_iter()
                .flatten()
                .cloned(),
        );
        result["looksWrong"] = wrong;
    }
}

/// `sc --frames-ms`: the moments after an effect is played, or after the Luau
/// of `--run` starts.
pub(crate) fn shot_frames(args: &ShotArgs, times: &str) -> Result<()> {
    let last = check_frames(times, args.crop.as_deref())?;
    let code = args
        .run
        .as_deref()
        .map(|code| crate::studio::automation::returning_luau_body(code, "--run code"))
        .transpose()?;
    let what = json!({
        "player": args.player, "studio": args.studio, "client": args.client,
        "view": args.view, "play": code.is_none(),
    });
    let output = args.path.as_deref().or(args.output.as_deref());
    let asked = (times, args.crop.as_deref(), output);
    let mut result = record_action(asked, None, what, |recording| {
        let mut said = json!({ "actionUnixMs": recording["startedUnixMs"] });
        for key in ["actionUnixMs", "effect", "looksWrong", "view"] {
            if !recording[key].is_null() {
                said[key] = recording[key].clone();
            }
        }
        if let Some(code) = &code {
            let client = recording["client"] == true;
            let run = json!({
                "code": format!("return DateTime.now().UnixTimestampMillis, (function(...) {code}\nend)(...)"),
                "client": client,
                "edit": !client,
                "player": args.player,
                "timeout": last / 1000 + 10,
            });
            let mut answer = daemon_result(op::LUAU, None, run, false, Some(&args.bridge))?;
            let returned = answer["results"].as_array_mut();
            let returned = returned.context("--run gave no answer; run it with `rbx l`")?;
            said["actionUnixMs"] = json!(returned.remove(0).as_f64().unwrap_or_default() as u64);
            if returned
                .iter()
                .any(|value| *value != json!({ "_type": "Nil" }))
            {
                said["result"] = crate::studio::automation::returned_value(&answer);
            }
        }
        Ok(said)
    })?;
    if app::output::compact_text_output() {
        crate::studio::automation::compact_input_result(op::INPUT, &mut result, None);
    }
    app::output::print_json_result(&result, false)
}

fn acts(actions: &[Value]) -> bool {
    actions
        .iter()
        .any(|a| !matches!(a["action"].as_str(), Some("wait" | "wait-for")))
}

pub(crate) fn input_only_waits(args: &InputArgs) -> bool {
    lift_trailing_input_options(&args.actions)
        .and_then(|lifted| input_actions(&lifted.actions))
        .is_ok_and(|actions| !acts(&actions))
}

/// `click Shop shot after.png`: the picture of a call written as its last
/// action.
fn lift_closing_shot(actions: &mut Vec<String>) -> Option<Option<PathBuf>> {
    let file = actions.last().filter(|last| is_image_file_name(last));
    let file = file.cloned().map(PathBuf::from);
    let at = actions.len().checked_sub(1 + usize::from(file.is_some()))?;
    let is_shot = matches!(actions[at].as_str(), "shot" | "screenshot" | "sc");
    if !is_shot || input_actions(&actions[..at]).is_err() {
        return None;
    }
    actions.truncate(at);
    Some(file)
}

fn read_input(args: &mut InputArgs) -> Result<(TrailingInputOptions, Vec<Value>)> {
    // `--read` before the actions ends at the first of them.
    let paths = &mut args.screen.read;
    if let Some(at) = paths.iter().position(|token| !action(token).is_empty()) {
        let mut tokens = paths.split_off(at);
        tokens.append(&mut args.actions);
        args.actions = tokens;
    }
    let mut lifted = lift_trailing_input_options(&args.actions)?;
    paths.append(&mut lifted.read);
    args.screen.no_settle |= lifted.no_settle;
    args.profile = lifted.profile.or(args.profile);
    args.failure_shot = lifted.failure_shot.take().or(args.failure_shot.take());
    args.frames_ms = lifted.frames_ms.take().or(args.frames_ms.take());
    args.crop = lifted.crop.take().or(args.crop.take());
    args.player = lifted.player.take().or(args.player.take());
    args.result = lifted.result.take().or(args.result.take());
    args.sample.append(&mut lifted.sample);
    let (view, before) = (std::mem::take(&mut lifted.view), &mut args.view);
    before.play.extend(view.play);
    args.view = CameraArgs {
        look_at: view.look_at.or(before.look_at.take()),
        from: view.from.or(before.from.take()),
        fov: view.fov.or(before.fov),
        play: std::mem::take(&mut before.play),
        no_ui: view.no_ui || before.no_ui,
        lit: view.lit || before.lit,
        ..CameraArgs::default()
    };
    let closing = lift_closing_shot(&mut lifted.actions);
    args.shot = lifted.shot.take().or(args.shot.take()).or(closing);
    // Without actions the call only looks: `inp -p 1 --shot`.
    let actions = input_actions(&lifted.actions)?;
    anyhow::ensure!(
        (args.profile.is_none() && args.frames_ms.is_none()) || acts(&actions),
        "Add an action, such as `rbx inp click PATH --frames-ms 0,250`"
    );
    anyhow::ensure!(
        args.sample.is_empty() || !actions.is_empty(),
        "--sample reads while actions run. Add them, such as `rbx inp hold W 2s --sample 'root(me).Position.Y'`, or `wait 2s` for a time without input"
    );
    anyhow::ensure!(
        args.view.look_at.is_some()
            || args.view.from.is_none() && args.view.fov.is_none() && args.view.play.is_empty(),
        "--from, --fov and --play need --look-at PATH"
    );
    anyhow::ensure!(
        args.view.look_at.is_none() && !args.view.no_ui
            || args.shot.is_some()
            || args.frames_ms.is_some(),
        "--look-at and --no-ui are for a picture: add --shot, or --frames-ms 0,100,250 for the frames after the input"
    );
    match (&args.frames_ms, &args.crop) {
        (Some(times), crop) => drop(check_frames(times, crop.as_deref())?),
        (None, Some(crop)) => bail!(
            "--crop shows a part of the frames of --frames-ms 0,100,250; for one picture add `rbx sc -p 1 --crop {crop}`"
        ),
        (None, None) => {}
    }
    if let Some(code) = &args.result {
        crate::studio::automation::returning_luau_body(code, "result expression")?;
    }
    Ok((lifted, actions))
}

pub(crate) fn check_input(mut args: InputArgs) -> Result<()> {
    read_input(&mut args).map(drop)
}

pub(crate) fn input(mut args: InputArgs, project: Option<&Path>) -> Result<()> {
    let (lifted, mut actions) = read_input(&mut args)?;
    if let Some(place) = lifted.place {
        crate::studio::target::choose_place(&place, project)?;
    }
    if let Some(seconds) = lifted.wait_seconds {
        args.bridge.wait_seconds = seconds;
    }
    if let Some(ports) = lifted.ports {
        args.bridge.ports = ports;
    }
    let project = lifted.project.as_deref().or(project);
    let warnings = actions
        .iter_mut()
        .filter_map(|a| a.as_object_mut()?.remove("warning"))
        .collect::<Vec<_>>();
    let run = args
        .result
        .as_deref()
        .map(|code| {
            anyhow::Ok(json!({
                "code": crate::studio::automation::returning_luau_body(code, "result expression")?,
                "client": true,
                "player": args.player,
                "timeout": 10,
                "bridgeWaitSeconds": args.bridge.wait_seconds,
                "bridgePorts": args.bridge.ports,
            }))
        })
        .transpose()?;
    let dispatch = || -> Result<Value> {
        if actions.is_empty() {
            let mut result = json!({"ok":true,"actions":0});
            if args.screen.asks(args.result.is_some()) {
                let request = args.screen.request(json!(args.player));
                let screen = daemon_result(op::UI, project, request, false, Some(&args.bridge));
                crate::studio::automation::add_screen(&mut result, screen, &args.screen);
            }
            return Ok(result);
        }
        daemon_result(
            op::INPUT,
            project,
            json!({
                "player": args.player,
                "actions": actions,
                "profileSeconds": args.profile,
                "timeAction": args.frames_ms.is_some(),
                "noSettle": args.screen.no_settle,
                "read": args.screen.read,
                "result": run,
                "sample": args.sample,
            }),
            false,
            Some(&args.bridge),
        )
    };
    let input = if let Some(times) = args.frames_ms.as_deref() {
        let client = json!({"player":args.player,"client":true,"fps":60,"view":args.view});
        let asked = (times, args.crop.as_deref(), None);
        record_action(asked, project, client, |recording| {
            let mut result = dispatch()?;
            if !recording["view"].is_null() {
                result["view"] = recording["view"].clone();
            }
            Ok(result)
        })
    } else {
        dispatch()
    };
    let mut result = match input {
        Ok(v) => v,
        Err(e) if args.failure_shot.is_some() => json!({"ok":false,"error":format!("{e:#}")}),
        Err(e) if !warnings.is_empty() => bail!("{e:#}. {}", warnings[0]),
        Err(e) => return Err(e),
    };
    if !warnings.is_empty() {
        result["warnings"] = json!(warnings);
    }
    let capture = |path: &Option<PathBuf>| {
        let output = path
            .clone()
            .map(crate::studio::automation::absolute_from_cwd);
        daemon_result(
            op::SHOT,
            project,
            json!({"output":output,"player":args.player,"client":true,"view":args.view,"noSettle":args.screen.no_settle || args.frames_ms.is_some()}),
            false,
            Some(&args.bridge),
        )
    };
    if result["ok"] == false
        && let Some(path) = &args.failure_shot
    {
        result["shot"] = capture(path).unwrap_or_else(|e| json!({"error":format!("{e:#}")}));
        if app::output::compact_text_output() {
            crate::studio::automation::compact_input_result(op::SHOT, &mut result["shot"], None);
            crate::studio::automation::compact_input_result(op::INPUT, &mut result, None);
        }
        app::output::print_json_output(&result, false)?;
        return Err(crate::app::output::ReportedFailure.into());
    }
    let mut requested_shot = None;
    // The follow-ups run on the same client once the actions are in, so one
    // call covers "act, then look": a typed observation and a screenshot.
    if result.get("ok") != Some(&Value::Bool(false)) {
        if let Some(run) = run.clone().filter(|_| result["readWhile"].is_null()) {
            let observed = daemon_result(op::LUAU, project, run, false, Some(&args.bridge))
                .context(
                    "Input completed. Retry just the observation with lc on the same player",
                )?;
            crate::studio::automation::put_returned(&mut result, "result", &observed);
        }
        if let Some(path) = &args.shot {
            let mut shot = capture(path)
                .context("Input completed. Retry just the capture with sc on the same player")?;
            result["shot"] = shot["path"].clone();
            if !shot["stillMoving"].is_null() {
                result["stillMoving"] = shot["stillMoving"].clone();
            }
            add_wrong(&mut result, &mut shot);
            if let Some(point) = shot.get("clickAs") {
                result["clickAs"] = point.clone();
            }
            requested_shot = path
                .clone()
                .map(|path| json!(crate::studio::automation::absolute_from_cwd(path)));
        }
    }
    if app::output::compact_text_output() {
        crate::studio::automation::compact_input_result(
            op::INPUT,
            &mut result,
            requested_shot.as_ref(),
        );
    }
    app::output::print_json_result(&result, false)
}

pub(crate) fn place_add(args: PlaceAddArgs, project: Option<&Path>) -> Result<()> {
    run_daemon(
        op::PLACE_ADD,
        project,
        json!({
            "placeId": args.place_id,
            "name": args.name,
            "gameId": args.game_id,
            "alias": args.alias,
            "root": args.root,
        }),
        false,
        None,
    )
}

pub(crate) fn place_rename(args: PlaceRenameArgs, project: Option<&Path>) -> Result<()> {
    run_daemon(
        op::PLACE_RENAME,
        project,
        json!({ "placeId": args.place_id, "alias": args.alias }),
        false,
        None,
    )
}

pub(crate) fn place_reorder(args: PlaceReorderArgs, project: Option<&Path>) -> Result<()> {
    run_daemon(
        op::PLACE_REORDER,
        project,
        json!({ "order": args.place_ids }),
        false,
        None,
    )
}

pub(crate) fn image_upload(args: ImageUploadArgs, project: Option<&Path>) -> Result<()> {
    if args.user == Some(0) || args.group == Some(0) {
        bail!("Creator IDs must be greater than zero");
    }
    let keyed =
        !args.login && cloud::assets::has_credential(&args.key_env, args.oauth_env.as_deref());
    let mut parameters = json!({
        "images": args.images,
        "userId": args.user,
        "groupId": args.group,
        "name": args.name,
        "description": args.description,
        "keyEnv": args.key_env,
        "oauthEnv": args.oauth_env,
        "waitSeconds": args.upload_wait_seconds,
        "via": upload_route(args.login, args.open_cloud, keyed),
    });
    let is_picture = |file: &String| cloud::assets::kind_of(file) == "Image";
    let batch = args.batch.enabled() || !args.images.iter().all(is_picture);
    if batch {
        let loaded = config::load_project(daemon_project_root(project), None)?;
        if let Some(result) = cloud::assets::prepare_batch(&loaded, &args.batch, &mut parameters)? {
            return app::output::print_json_output(&result, false);
        }
    }
    let root = config::project_or_current_folder(daemon_project_root(project))?;
    if !batch {
        cloud::assets::check_images(&root, &args.images).map_err(cloud::command::cloud_error)?;
    }
    if keyed && cloud::assets::names_creator(&parameters) {
        let result =
            cloud::assets::upload(&root, &parameters, None).map_err(cloud::command::cloud_error)?;
        return app::output::print_json_output(&result, false);
    }
    run_daemon(
        op::IMAGE_UPLOAD,
        project,
        parameters,
        false,
        Some(&args.bridge),
    )
}

/// The route an upload asks for: the Studio login when asked, Open Cloud
/// when asked or when the caller holds a credential (`keyed`), which the
/// background process may not see, and otherwise whichever is there.
fn upload_route(login: bool, open_cloud: bool, keyed: bool) -> Option<&'static str> {
    if login {
        Some("login")
    } else {
        (open_cloud || keyed).then_some("open-cloud")
    }
}

#[cfg(test)]
mod open_check_tests {
    use super::*;

    #[test]
    fn a_place_that_nobody_waits_for_is_only_opened() {
        crate::daemon::TEST_DAEMON.set(Some(|operation, _| {
            assert_eq!(operation, op::STUDIO_OPEN, "asked more than to open it");
            json!({ "ok": true, "pid": std::process::id(), "gameId": 10, "placeId": 20 })
        }));
        let args = StudioReopenArgs {
            file: Some("10:20".into()),
            check: false,
            no_wait: true,
            bridge: BridgeConnectionArgs::local(0.1),
        };
        let told = app::output::capture_json_output(|| studio_reopen(args, None));
        crate::daemon::TEST_DAEMON.set(None);
        assert_eq!(told.unwrap()["placeId"], 20);
    }

    #[test]
    fn a_shot_after_the_input_gives_the_size_a_click_takes() {
        use clap::FromArgMatches;
        let answer = |line: &str| {
            let matches = InputArgs::augment_args(clap::Command::new("inp"))
                .get_matches_from(line.split_whitespace());
            let args = InputArgs::from_arg_matches(&matches).unwrap();
            app::output::capture_output(app::output::CaptureMode::Text, || input(args, None))
                .1
                .unwrap()
        };
        crate::daemon::TEST_DAEMON.set(Some(|operation, params| {
            if operation == op::INPUT {
                return json!({"ok": params["actions"][0]["action"] == "key-press", "actions": 1});
            }
            assert_eq!(operation, op::SHOT);
            json!({
                "ok": true, "action": "shot", "path": "a.png", "width": 2199, "height": 886,
                "window": "Client", "target": "play-client", "deviceSimulation": false,
                "clickAs": "X,Y@2199", "looksWrong": ["Hud.Play: 20x20 px, too small to tap"],
            })
        }));
        let after = answer("inp key E --shot a.png");
        let failed = answer("inp click X --failure-shot a.png");
        crate::daemon::TEST_DAEMON.set(None);
        assert_eq!(
            after,
            json!({
                "shot": "a.png", "clickAs": "X,Y@2199",
                "looksWrong": ["Hud.Play: 20x20 px, too small to tap"],
            })
        );
        assert_eq!(
            failed,
            json!({
                "ok": false, "actions": 1,
                "shot": {
                    "path": "a.png", "clickAs": "X,Y@2199",
                    "looksWrong": ["Hud.Play: 20x20 px, too small to tap"],
                },
            })
        );
    }

    #[test]
    fn what_a_call_reads_ends_where_an_action_or_option_starts() {
        use clap::FromArgMatches;
        let read = |line: &[&str]| {
            let matches = InputArgs::augment_args(clap::Command::new("inp"))
                .get_matches_from([&["inp"][..], line].concat());
            let mut args = InputArgs::from_arg_matches(&matches).unwrap();
            let (_, actions) = read_input(&mut args).unwrap();
            (
                args.screen.read,
                args.screen.no_settle,
                args.player,
                actions,
            )
        };
        let click = json!({ "action": "click", "path": "Shop.Buy" });
        let paths = vec![
            "Trade.Ask.Text".to_string(),
            "LocalPlayer@Coins".to_string(),
        ];
        for line in [
            &[
                "-p",
                "1",
                "click",
                "Shop.Buy",
                "--read",
                "Trade.Ask.Text",
                "LocalPlayer@Coins",
            ][..],
            &[
                "--read",
                "Trade.Ask.Text",
                "LocalPlayer@Coins",
                "click",
                "Shop.Buy",
                "-p",
                "1",
            ],
            &[
                "click",
                "Shop.Buy",
                "--read",
                "Trade.Ask.Text",
                "LocalPlayer@Coins",
                "-p",
                "1",
            ],
        ] {
            assert_eq!(
                read(line),
                (
                    paths.clone(),
                    false,
                    Some("1".to_string()),
                    vec![click.clone()]
                ),
                "{line:?}"
            );
        }
        let (paths, no_settle, _, actions) =
            read(&["click", "Shop.Buy", "--no-settle", "--read=Trade.Ask"]);
        assert_eq!((paths, no_settle), (vec!["Trade.Ask".to_string()], true));
        assert_eq!(actions, [click]);
        assert!(read(&["--read", "Trade.Ask"]).3.is_empty());
    }

    #[test]
    fn a_call_without_actions_reads_the_screen_before_its_result() {
        use clap::FromArgMatches;
        let answer = |line: &[&str]| {
            let matches = InputArgs::augment_args(clap::Command::new("inp"))
                .get_matches_from([&["inp"][..], line].concat());
            let args = InputArgs::from_arg_matches(&matches).unwrap();
            app::output::capture_output(app::output::CaptureMode::Text, || input(args, None))
                .1
                .unwrap()
        };
        crate::daemon::TEST_DAEMON.set(Some(|operation, params| match operation {
            op::UI => {
                assert_eq!(params["noSettle"], false);
                json!({ "ok": true, "values": { "Trade.Ask.Text": "Accept?" } })
            }
            op::LUAU => json!({ "results": [7] }),
            _ => {
                assert_eq!(params["read"], json!(["Trade.Ask.Text"]));
                assert_eq!(params["noSettle"], true);
                json!({ "ok": true, "actions": 1, "changed": "nothing" })
            }
        }));
        let looked = answer(&["--read", "Trade.Ask.Text", "--result", "f()"]);
        let clicked = answer(&["click", "A", "--read", "Trade.Ask.Text", "--no-settle"]);
        crate::daemon::TEST_DAEMON.set(None);
        assert_eq!(
            looked,
            json!({ "read": { "Trade.Ask.Text": "Accept?" }, "result": 7 })
        );
        assert_eq!(clicked, json!({ "changed": "nothing" }));
    }

    fn words(line: &str) -> Vec<String> {
        line.split_ascii_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn input_waits_keep_units_and_alternatives() {
        let lifted=lift_trailing_input_options(&words("wait-for A 15 wait-any A|B 300ms wait-clickable B 90s click-if-visible B --frames-ms 0,250 --profile 1")).unwrap();
        let actions = input_actions(&lifted.actions).unwrap();
        assert_eq!(actions[0]["ms"], 15_000);
        assert!(actions[0].get("warning").is_none());
        assert_eq!(actions[1]["path"], "A|B");
        assert_eq!(actions[1]["ms"], 300);
        assert_eq!(actions[2]["actionable"], true);
        assert_eq!(actions[2]["ms"], 60000);
        assert_eq!(actions[3]["optional"], true);
        assert_eq!(lifted.frames_ms.as_deref(), Some("0,250"));
        assert_eq!(lifted.profile, Some(1.));
        let options = lift_trailing_input_options(&words(
            "click X --frames-ms=0,250 --profile=1 --failure-shot=F",
        ))
        .unwrap();
        assert_eq!(options.actions, ["click", "X"]);
        assert_eq!(options.frames_ms, lifted.frames_ms);
        assert_eq!(options.profile, lifted.profile);
        assert_eq!(options.failure_shot, Some(Some("F".into())));
        let options =
            lift_trailing_input_options(&words("click X --failure-shot --shot out.PNG --result r"))
                .unwrap();
        assert_eq!(options.actions, ["click", "X"]);
        assert_eq!(options.failure_shot, Some(None));
        assert_eq!(options.shot, Some(Some("out.PNG".into())));
        assert_eq!(options.result.as_deref(), Some("r"));
        let options = lift_trailing_input_options(&words(
            "hold W 2s --sample a --sample b --shot --look-at Workspace.Car --from -1,2,3 --no-ui",
        ))
        .unwrap();
        assert_eq!(options.actions, ["hold", "W", "2s"]);
        assert_eq!(options.sample, ["a", "b"]);
        let view = CameraArgs {
            look_at: Some("Workspace.Car".into()),
            from: Some("-1,2,3".into()),
            no_ui: true,
            ..CameraArgs::default()
        };
        assert_eq!((options.view, options.shot), (view, Some(None)));
        assert!(
            frame_offsets("0,100ms")
                .unwrap_err()
                .to_string()
                .contains("--frames-ms 0,100")
        );
        for (duration, ms) in [
            ("5.0", 5000),
            ("5", 5000),
            ("60.0", 60000),
            ("61", 61),
            ("61.5", 62),
            ("5ms", 5),
        ] {
            let actions = input_actions(&words(&format!("wait-for X {duration}"))).unwrap();
            assert_eq!(actions[0]["ms"], ms);
        }
        let gone = input_actions(&words("wait-gone A|B 2s click C")).unwrap();
        assert_eq!(
            gone[0],
            json!({ "action": "wait-for", "path": "not A and not B", "ms": 2000 })
        );
    }

    #[test]
    fn input_understands_other_spellings_and_points_on_a_picture() {
        for (typed, meant) in [
            ("sleep 500 pause 2s", "wait 500 wait 2s"),
            ("tap Shop.Buy tap 640,300", "click Shop.Buy click 640,300"),
            (
                "key W 2s key E 1500 key One",
                "hold W 2s hold E 1500 key One",
            ),
        ] {
            let read = |line| input_actions(&words(line)).unwrap();
            assert_eq!(read(typed), read(meant), "{typed}");
        }
        assert_eq!(
            input_actions(&words("click 640,300@1391 drag 1,2@1391 30,40@1391")).unwrap(),
            [
                json!({"action": "click", "x": 640, "y": 300, "ofWidth": 1391}),
                json!({"action": "drag", "x": 1, "y": 2, "ofWidth": 1391, "toX": 30, "toY": 40, "toOfWidth": 1391}),
            ]
        );
        assert_eq!(
            input_actions(&words("down A up click B right-up dismiss dismiss 5,6")).unwrap(),
            [
                json!({"action": "mouse-down", "path": "A"}),
                json!({"action": "mouse-up"}),
                json!({"action": "click", "path": "B"}),
                json!({"action": "mouse-up", "button": "right"}),
                json!({"action": "dismiss"}),
                json!({"action": "dismiss", "x": 5, "y": 6}),
            ]
        );
        let refusal = input_actions(&words("click 640.5,300"))
            .unwrap_err()
            .to_string();
        assert!(
            refusal.contains("'640.5,300' is no point; write X,Y"),
            "{refusal}"
        );
        let mut actions = words("click Shop.Open screenshot after.png");
        let shot = lift_closing_shot(&mut actions);
        assert_eq!(shot, Some(Some("after.png".into())));
        assert_eq!(actions, ["click", "Shop.Open"]);
        for whole in [
            "click Shop.Open",
            "click Shop shot out.png click B",
            "shot Shop a.png",
        ] {
            assert_eq!(lift_closing_shot(&mut words(whole)), None, "{whole}");
        }
    }

    #[test]
    fn fingers_go_down_move_and_lift_on_their_own() {
        let read = |line| input_actions(&words(line)).unwrap();
        let moved = |finger: i32, x: i32, y: i32, ms: Option<u64>| json!({ "action": "touch-move", "finger": finger, "byX": x, "byY": y, "ms": ms });
        assert_eq!(
            read(
                "touch 1 200,600 touch-move 1 +0,-80 touch-move 1 -40,0 2s touch 3 Gun.Fire touch-up 3"
            ),
            [
                json!({ "action": "touch", "finger": 1, "x": 200, "y": 600, "ms": null }),
                moved(1, 0, -80, None),
                moved(1, -40, 0, Some(2000)),
                json!({ "action": "touch", "finger": 3, "path": "Gun.Fire", "ms": null }),
                json!({ "action": "touch-up", "finger": 3, "ms": null }),
            ]
        );
        assert_eq!(
            read("pinch 600,300 100 300 400 wait 5")[..5],
            [
                json!({ "action": "touch", "finger": 9, "x": 600, "y": 300, "byX": -50, "byY": 0 }),
                json!({ "action": "touch", "finger": 10, "x": 600, "y": 300, "byX": 50, "byY": 0 }),
                moved(9, -100, 0, Some(400)),
                moved(10, 100, 0, Some(400)),
                json!({ "action": "touch-up", "finger": 9 }),
            ]
        );
        for (typed, wanted) in [
            ("touch 640,300", "e.g. touch 1 200,600"),
            ("touch-move 1", "e.g. touch-move 1 +0,-80 500"),
            ("pinch 1,2 100", "e.g. pinch 600,300 100 300"),
        ] {
            let refusal = input_actions(&words(typed)).unwrap_err().to_string();
            assert!(refusal.ends_with(wanted), "{refusal}");
        }
    }

    #[test]
    fn a_list_walks_to_things_and_looks_at_them() {
        assert_eq!(
            input_actions(&words(
                "go Workspace.Counter key E go 10,2,-5 90s look Workspace.Sign look 1,2,3"
            ))
            .unwrap(),
            [
                json!({ "action": "go", "path": "Workspace.Counter", "ms": null }),
                json!({ "action": "key-press", "key": "E" }),
                json!({ "action": "go", "path": "10,2,-5", "ms": 90_000 }),
                json!({ "action": "look", "path": "Workspace.Sign", "ms": null }),
                json!({ "action": "look", "path": "1,2,3", "ms": null }),
            ]
        );
    }

    #[test]
    fn sticks_and_triggers_are_moved_as_far_as_asked() {
        let actions = input_actions(&words("stick L 0.5,-1 trigger R2 0.25")).unwrap();
        assert_eq!(
            actions,
            [
                json!({ "action": "stick", "stick": "L", "axisX": 0.5, "axisY": -1.0 }),
                json!({ "action": "trigger", "trigger": "R2", "value": 0.25 }),
            ]
        );
        for (typed, wrong) in [
            ("stick L 1", "X,Y pair"),
            ("stick L a,1", "stick X"),
            ("stick L 1,b", "stick Y"),
            ("stick up 1,1", "use L or R"),
            ("trigger R2 full", "between 0 and 1"),
            ("trigger A 1", "use L2 or R2"),
        ] {
            let refused = input_actions(&words(typed)).unwrap_err().to_string();
            assert!(refused.contains(wrong), "{refused}");
        }
    }

    #[test]
    fn a_status_in_text_leaves_out_what_it_says_twice_or_not_at_all() {
        let client = |id: &str, role: &str, pid: u32| json!({ "runtimeId": id, "role": role, "pid": pid, "placeName": "Shop" });
        let status = |others: u32, version: u64, pending: u64| {
            json!({
                "clients": [client("a", "edit", 1), client("b", "play-server", others)],
                "selected": "a", "persistence": {}, "teamCreate": true,
                "placeVersion": version, "liveSync": { "running": true, "pending": pending },
            })
        };
        let mut one = status(1, 0, 0);
        trim_status_text(&mut one);
        assert_eq!(
            one,
            json!({
                "clients": [{ "role": "edit", "pid": 1, "placeName": "Shop" }, { "role": "play-server" }],
                "persistence": {}, "liveSync": { "running": true },
            })
        );
        let mut two = status(2, 7, 3);
        two.as_object_mut().unwrap().remove("persistence");
        let whole = two.clone();
        trim_status_text(&mut two);
        assert_eq!(two, whole);

        let operation = |verdict: &str| json!({ "verdict": verdict, "rva": 7 });
        let found = ["ready", "missing", "ready"].map(operation);
        let mut native = json!({ "ok": true, "nativeOperations": { "operations": found } });
        summarize_native_operations(&mut native);
        assert_eq!(
            native,
            json!({ "ok": true, "native": { "ready": 2, "missing": 1 } })
        );
    }

    #[test]
    fn a_picture_with_wrong_moments_is_refused_before_the_steps_ahead_of_it() {
        use clap::Parser as _;
        let check = |words: &[&str]| {
            let typed = [&["rbx", "sc", "a.png"], words].concat();
            crate::cli::queue::check(crate::cli::Cli::try_parse_from(typed).unwrap().command)
        };
        assert!(check(&[]).is_ok());
        assert!(check(&["--frames-ms", "0,250"]).is_ok());
        assert!(check(&["--frames-ms", "0,soon"]).is_err());
        assert!(check(&["--frames-ms", "0", "--crop", "here"]).is_err());
    }

    #[test]
    fn places_are_named_and_ordered_by_their_ids() {
        use clap::Parser as _;
        crate::daemon::TEST_DAEMON.set(Some(
            |operation, params| json!({ "asked": [operation, params] }),
        ));
        for (words, operation, parameters) in [
            (
                &["pn", "7", "match"][..],
                op::PLACE_RENAME,
                json!({ "placeId": 7, "alias": "match" }),
            ),
            (
                &["po", "8", "7"],
                op::PLACE_REORDER,
                json!({ "order": [8, 7] }),
            ),
        ] {
            let typed = [&["rbx"], words].concat();
            let command = crate::cli::Cli::try_parse_from(typed).unwrap().command;
            let answer = crate::app::output::capture_json_output(|| {
                crate::cli::dispatch::dispatch(command, None)
            });
            assert_eq!(answer.unwrap()["asked"], json!([operation, parameters]));
        }
        crate::daemon::TEST_DAEMON.set(None);
    }

    #[test]
    fn a_refused_input_action_names_the_right_spelling() {
        let usage = input_actions(&words("no-such-action"))
            .unwrap_err()
            .to_string();
        for action in ["wait-gone", "wait-clickable", "click-if-visible"] {
            assert!(usage.contains(action));
        }
        let missing = input_actions(&words("up down")).unwrap_err().to_string();
        assert_eq!(
            missing,
            "Input action 'down' needs a GUI path, a Workspace path, X,Y or a key"
        );
        for (typed, option) in [
            ("sample root(me).Position", "`--sample root(me).Position`"),
            ("shot out.png", "`--shot out.png`"),
            ("screenshot out.png", "`--shot out.png`"),
            ("result ready", "`--result ready`"),
            ("read Shop.Title", "`--read Shop.Title`"),
        ] {
            let refusal = input_actions(&words(&format!("click X {typed}")))
                .unwrap_err()
                .to_string();
            assert!(refusal.contains(option) && refusal.contains("nothing was sent"));
        }
    }

    #[test]
    fn a_status_in_text_leaves_out_what_nobody_acts_on() {
        use app::output::CaptureMode::{Json, Text};
        fn edit() -> Value {
            json!({
                "role": "edit", "pid": 7, "placeName": "Shop.rbxl", "gameId": 0, "placeId": 0,
                "localFile": "/games/Shop.rbxl", "runtimeId": "e", "launchNonce": "n",
                "channels": 2, "ports": [1], "bridgeVersion": "1", "bridgeBuildUnix": 1,
            })
        }
        fn server() -> Value {
            json!({
                "role": "play-server", "pid": 7, "placeName": "Shop.rbxl", "placeId": 5,
                "runtimeId": "s", "channels": 1,
            })
        }
        let answer = |mode, daemon| {
            crate::daemon::TEST_DAEMON.set(Some(daemon));
            let args = StudioStatusArgs {
                all: false,
                bridge: BridgeConnectionArgs::default_connection(),
            };
            let (outcome, printed, _) = app::output::capture_output(mode, || {
                let mut result = studio_status_result(&args, None)?;
                shorten_status(&mut result);
                app::output::print_json_output(&result, false)
            });
            crate::daemon::TEST_DAEMON.set(None);
            outcome.unwrap();
            printed.unwrap()
        };

        let playing: crate::daemon::TestAnswer = |operation, _| {
            assert_eq!(operation, op::STUDIO_STATUS);
            json!({
                "ok": true, "clients": [edit(), server()], "selected": "e", "studios": [1],
                "studioState": {}, "availableDataModels": ["Edit"], "placeVersion": 0,
                "teamCreate": false, "persistence": "unsaved", "error": null, "notes": [],
                "liveSync": { "running": true, "pending": 0 },
                "diagnosis": { "verdict": "connected", "processes": [7] },
                "nativeOperations": { "operations": [
                    { "operation": "save", "verdict": "native" },
                    { "operation": "open", "verdict": "native" },
                    { "operation": "close", "verdict": "degraded" },
                    { "operation": "look" },
                ] },
            })
        };
        assert_eq!(
            answer(Text, playing),
            json!({
                "ok": true, "persistence": "unsaved", "liveSync": { "running": true },
                "clients": [
                    { "role": "edit", "pid": 7, "placeName": "Shop.rbxl" },
                    { "role": "play-server", "placeId": 5 },
                ],
                "diagnosis": { "verdict": "connected" },
                "native": { "native": 2, "degraded": 1, "unknown": 1 },
            })
        );
        let whole = answer(Json, playing);
        assert_eq!(whole["clients"][0]["runtimeId"], "e");
        assert_eq!(whole["clients"][0]["gameId"], 0);
        for gone in ["channels", "ports", "bridgeVersion", "bridgeBuildUnix"] {
            assert!(whole["clients"][0][gone].is_null(), "{gone}");
        }
        for kept in [
            "selected",
            "placeVersion",
            "teamCreate",
            "availableDataModels",
        ] {
            assert!(!whole[kept].is_null(), "{kept}");
        }
        assert_eq!(whole["diagnosis"]["processes"], json!([7]));
        assert_eq!(whole["liveSync"]["pending"], 0);
        assert!(whole["nativeOperations"]["operations"].is_array());
        assert!(whole["studios"].is_null() && whole["native"].is_null());

        // What tells two Studios apart stays, and so does what is pending.
        let of_two: crate::daemon::TestAnswer = |_, _| {
            let mut other = edit();
            other["pid"] = json!(8);
            json!({
                "ok": true, "clients": [edit(), other], "selected": "e", "placeVersion": 3,
                "liveSync": { "running": true, "pending": 2 }, "teamCreate": true,
            })
        };
        let two = answer(Text, of_two);
        assert_eq!(
            (&two["selected"], &two["clients"][1]["runtimeId"]),
            (&json!("e"), &json!("e"))
        );
        assert_eq!(
            (&two["placeVersion"], &two["teamCreate"]),
            (&json!(3), &json!(true))
        );
        assert_eq!(two["liveSync"]["pending"], 2);

        // Where the daemon cannot tell which one is meant, all are listed.
        let unsure: crate::daemon::TestAnswer = |operation, _| {
            if operation == op::STUDIO_STATUS {
                return json!({ "daemonRefuses": "More than one Studio runtime matches this project" });
            }
            assert_eq!(operation, op::STUDIOS);
            json!({ "ok": true, "studios": [1], "clients": [edit(), server()], "orphans": [9] })
        };
        assert_eq!(
            answer(Text, unsure),
            json!({
                "clients": [
                    { "role": "edit", "pid": 7, "placeName": "Shop.rbxl" },
                    { "role": "play-server", "placeId": 5 },
                ],
                "orphans": [9],
            })
        );
    }

    #[test]
    fn the_wait_for_a_launched_studio_leaves_the_looking_to_the_daemon() {
        crate::daemon::TEST_DAEMON.set(Some(|_, params| {
            let connected = params["waitSeconds"].as_f64() > Some(0.0);
            let studio = json!([{ "pid": params["connects"], "role": "edit" }]);
            json!({ "clients": if connected { studio } else { json!([]) } })
        }));
        let mut launched = json!({ "pid": u32::MAX });
        let outcome = wait_for_launched_studio(None, &mut launched, 1.0);
        crate::daemon::TEST_DAEMON.set(None);
        outcome.unwrap();
        assert_eq!(launched["connected"], true);
    }

    #[test]
    fn sampled_input_names_no_place_for_its_recording() {
        crate::daemon::TEST_DAEMON.set(Some(|operation, params| {
            if operation == op::RECORD_START {
                assert!(params.get("output").is_none() && params.get("directory").is_none());
            }
            json!({"recordingId":"r"})
        }));
        let outcome = record_action(("0", None, None), None, json!({}), |_| bail!("no input"));
        crate::daemon::TEST_DAEMON.set(None);
        assert_eq!(outcome.unwrap_err().to_string(), "no input");

        crate::daemon::TEST_DAEMON.set(Some(|_, _| {
            json!({ "recordingId": "r", "note": "Not allowed, so there is no video; `rbx re` tells more" })
        }));
        for (what, instead) in [
            (json!({}), "`rbx inp click PATH shot A.png`"),
            (json!({ "play": false }), "`rbx sc --no-settle`"),
        ] {
            let refused =
                record_action(("0", None, None), None, what, |_| unreachable!()).unwrap_err();
            let refused = refused.to_string();
            assert!(refused.contains("so there is no video. Take") && refused.ends_with(instead));
        }
        crate::daemon::TEST_DAEMON.set(None);
    }

    #[test]
    fn moments_count_from_the_play_of_an_effect_or_the_start_of_the_code() {
        use clap::FromArgMatches;
        let ask = |line: &[&str]| {
            let matches = ShotArgs::augment_args(clap::Command::new("sc"))
                .try_get_matches_from([&["sc"][..], line].concat())
                .map_err(|error| error.to_string())?;
            let args = ShotArgs::from_arg_matches(&matches).unwrap();
            let times = args.frames_ms.clone().unwrap();
            let (outcome, answer, _) =
                app::output::capture_output(app::output::CaptureMode::Text, || {
                    shot_frames(&args, &times)
                });
            outcome
                .map(|()| answer.unwrap())
                .map_err(|error| format!("{error:#}"))
        };
        crate::daemon::TEST_DAEMON.set(Some(|operation, params| match operation {
            op::RECORD_START => {
                assert_eq!(params["maxSeconds"], 120);
                let plays = params["play"] == true;
                assert_eq!(plays, params["view"]["lookAt"] == "ReplicatedStorage.Hit");
                json!({
                    "recordingId": "r", "startedUnixMs": 1000, "client": !plays,
                    "actionUnixMs": plays.then_some(1500),
                    "effect": plays.then_some("1 burst of 30 particles, gone after 0.5 s"),
                    "looksWrong": plays.then_some(["a texture did not load"]),
                })
            }
            op::LUAU => {
                assert_eq!(
                    (&params["client"], &params["edit"]),
                    (&json!(true), &json!(false))
                );
                let code = params["code"].as_str().unwrap();
                assert!(code.starts_with("return DateTime.now().UnixTimestampMillis, "));
                assert!(code.contains("VFX.hit(root(), 1)"));
                json!({ "results": [2000.0, "done"] })
            }
            _ => json!({
                "path": "missing.mp4",
                "sounds": params["actionMs"],
                "looksWrong": ["slides"],
            }),
        }));
        let hit = ["--look-at", "ReplicatedStorage.Hit", "hit.png"];
        let played = ask(&[&hit[..], &["--frames-ms", "0,1"]].concat()).unwrap();
        let ran = ask(&["-p", "1", "--run", "VFX.hit(root(), 1)", "--frames-ms", "0"]).unwrap();
        crate::daemon::TEST_DAEMON.set(None);
        assert_eq!(
            played["effect"],
            "1 burst of 30 particles, gone after 0.5 s"
        );
        assert_eq!(ran["result"], "done");
        assert_eq!(
            (&played["sounds"], &ran["sounds"]),
            (&json!(500), &json!(1000)),
            "times count from the action"
        );
        assert_eq!(
            played["looksWrong"],
            json!(["slides", "a texture did not load"])
        );
        for (answer, action) in [(&played, "played"), (&ran, "ran")] {
            assert!(
                answer["framesReviewError"].is_string(),
                "{action}: {answer}"
            );
        }
        assert!(ask(&["--run", "f()"]).unwrap_err().contains("--frames-ms"));
        let crop = ask(&["--frames-ms", "0", "--crop", "Hud"]).unwrap_err();
        assert!(crop.contains("X,Y,WIDTH,HEIGHT"), "{crop}");
        assert!(
            ask(&["--frames-ms", "0", "--run", "f("])
                .unwrap_err()
                .contains("--run code")
        );
    }

    #[test]
    fn ro_asks_for_the_given_file_or_place_else_the_place_pin() {
        let root = crate::tests::support::temp_dir("ro-parameters");
        let file = root.join("Place.rbxl");
        std::fs::write(&file, []).unwrap();
        let asked = |pin: &str, target: Option<&Path>| {
            let _selection = app::context::select_automation_for_thread(
                None,
                PathBuf::new(),
                Some(pin.to_string()),
            );
            reopen_parameters(target, Some(root.as_path()), false)
                .map_err(|error| error.to_string())
        };
        assert_eq!(
            asked("123", Some(&file)),
            Ok(
                json!({ "file": place_file_path(&file), "pin": "123", "check": false, "persistentPin": null })
            )
        );
        assert_eq!(
            asked("10:123", Some(Path::new("4567:123"))),
            Ok(
                json!({ "place": "4567:123", "pin": "10:123", "check": false, "persistentPin": null })
            )
        );
        assert!(
            asked("123", Some(Path::new("+123")))
                .is_err_and(|error| error.starts_with("\"+123\" is not a place"))
        );
        for pin in ["123", "4567:123"] {
            assert_eq!(
                asked(pin, None),
                Ok(json!({ "pin": pin, "check": false, "persistentPin": null }))
            );
        }
        for pin in [
            "lobby",
            "Place1 - Roblox Studio",
            "Place1.rbxl",
            "places/missing.rbxl",
            "+123",
            "99999999999999999999",
        ] {
            assert_eq!(
                asked(pin, None),
                Ok(json!({ "pin": null, "check": false, "persistentPin": null }))
            );
        }
        assert!(
            asked(&file.display().to_string(), None).is_ok_and(|asked| asked["pin"].is_string())
        );
        std::fs::create_dir_all(root.join("lobby")).unwrap();
        std::fs::write(
            root.join("renium.experience.json"),
            json!({ "gameId": 4567, "places": { "lobby": { "root": "lobby", "placeId": 123 } } })
                .to_string(),
        )
        .unwrap();
        for (pin, asks) in [
            ("123", None),
            ("4567:123", None),
            ("4567:9", Some("4567:9")),
        ] {
            assert_eq!(
                asked(pin, None),
                Ok(json!({ "pin": asks, "check": false, "persistentPin": null }))
            );
        }
    }

    #[test]
    fn ro_check_answers_from_the_project_files_and_never_starts_a_daemon() {
        let experience = crate::tests::support::temp_dir("ro-check-offline");
        let root = experience.join("main");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join(".renium")).unwrap();
        std::fs::create_dir_all(experience.join("lobby")).unwrap();
        std::fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"sourceRoot":"src","tree":{}}"#,
        )
        .unwrap();
        let places =
            json!({ "main": { "root": "main" }, "lobby": { "root": "lobby", "placeId": 123 } });
        std::fs::write(
            experience.join("renium.experience.json"),
            json!({ "gameId": 77, "places": places }).to_string(),
        )
        .unwrap();
        std::fs::write(
            root.join(".renium/live-watch-state.enabled"),
            json!({ "version": 1, "target": "published:77:5" }).to_string(),
        )
        .unwrap();
        let _selection = app::context::select_automation_for_thread(
            None,
            root.join("renium.project.jsonc"),
            None,
        );
        crate::daemon::TEST_DAEMON.set(Some(|_, _| Value::Null));
        let check = |target: Option<&str>| {
            let parameters = reopen_parameters(target.map(Path::new), Some(&root), true).unwrap();
            let mut missing = |id: i64| anyhow::bail!("Roblox returned no universe for place {id}");
            reopen_check_with(Some(&root), parameters, &mut missing)
                .map(|answer| (answer["reason"].clone(), answer["target"].clone()))
                .map_err(|error| error.to_string())
        };
        let answers = [
            check(None),
            check(Some("123")),
            check(Some("10:9")),
            check(Some("9")),
        ];
        let offline = reopen_check(
            Some(&root),
            reopen_parameters(None, Some(&root), true).unwrap(),
        )
        .unwrap();
        crate::daemon::TEST_DAEMON.set(None);
        assert!(
            open_status_line(&json!({"alreadyOpen":true,"connected":true}))
                .contains("and connected")
        );
        assert!(
            open_status_line(&json!({"alreadyOpen":true,"connected":false}))
                .contains("not connected")
        );
        assert_eq!(
            open_check_text(&offline),
            "Would open place 5 of universe 77 (live sync)\nNo matching Studio detected. No daemon is running."
        );
        assert_eq!(offline["daemon"], false);
        assert_eq!(
            answers,
            [
                Ok((json!("live sync"), json!({ "gameId": 77, "placeId": 5 }))),
                Ok((json!("given"), json!({ "gameId": 77, "placeId": 123 }))),
                Ok((json!("given"), json!({ "gameId": 10, "placeId": 9 }))),
                Err(
                    "Renium does not know the universe of place 9 (Roblox returned no universe for place 9); pass UNIVERSE_ID:9."
                        .to_string()
                ),
            ]
        );
        for folder in [&experience, &root] {
            assert!(
                !folder.join("RENIUM.md").exists(),
                "a check writes no project instructions"
            );
        }
    }

    #[test]
    fn pictures_of_an_action_tell_what_was_heard() {
        crate::daemon::TEST_DAEMON.set(Some(|op, params| match op {
            op::RECORD_START => {
                assert_eq!(params["audio"], !cfg!(target_os = "macos"));
                json!({"recordingId": "r", "startedUnixMs": 1000})
            }
            _ => json!({"path": "none.mp4", "audio": true, "heard": {"hits": [0.1]}}),
        }));
        let acted = |_: &Value| Ok(json!({"ok": true, "actionUnixMs": 1200}));
        let result = record_action(("0,10", None, None), None, json!({"player": "1"}), acted);
        crate::daemon::TEST_DAEMON.set(None);
        let result = result.unwrap();
        assert_eq!(
            [&result["audio"], &result["heard"]["hits"]],
            [&json!(true), &json!([0.1])]
        );
    }
}
