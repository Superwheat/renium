use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Map, Value, json};

use super::parameters::{absolutize_files, assignments};
use super::routes::{Access, RouteArgs};
use super::{CloudIdentity, execute_one, execute_with_identity};
use crate::app;
use crate::automation::{Failure, op};
use crate::daemon::daemon_project_root;
use crate::project::config;
use crate::project::experience::{
    no_place_chosen, resolve_experience_game_id, resolve_experience_place,
};
use crate::system::files::absolutize_for_daemon as absolute_path;

#[derive(Args)]
pub(crate) struct OpenCloudArgs {
    #[arg(
        long,
        global = true,
        default_value = "ROBLOX_API_KEY",
        help = "Read the API key from this environment variable"
    )]
    key_env: String,
    #[arg(
        long,
        global = true,
        value_name = "NAME",
        help = "Use this stored API key"
    )]
    key: Option<String>,
    #[arg(
        long,
        global = true,
        value_name = "ENV",
        help = "Send the OAuth token in this environment variable instead of a key"
    )]
    oauth_env: Option<String>,
    #[arg(long, global = true, help = "Send requests without credentials")]
    anonymous: bool,
    #[arg(
        long,
        global = true,
        value_name = "ID",
        help = "Universe for {universe} in paths (default: the project's experience)"
    )]
    universe: Option<i64>,
    #[arg(
        long,
        global = true,
        value_name = "ID",
        help = "Place for {place} in paths (default: the project's place; a numeric --place works too)"
    )]
    place_id: Option<i64>,
    #[command(subcommand)]
    command: OpenCloudCommand,
}

#[derive(Subcommand)]
enum OpenCloudCommand {
    #[command(
        about = "Show the active API key's scopes, or without a key what the user allows in Studio, or store keys with add, list, remove and use"
    )]
    Key(KeyArgs),
    #[command(
        about = "List the experiences the key can reach, or without a key those of the open Studio's account, or find one by name"
    )]
    Games(GamesArgs),
    #[command(about = "Download a place the key can reach, optionally into a new project")]
    Fetch(FetchArgs),
    #[command(about = "List native Open Cloud operations")]
    Routes(super::routes::RoutesArgs),
    #[command(
        about = "Manage persistent data stores",
        before_help = super::routes::category_help("data")
    )]
    Data(super::routes::RouteArgs),
    #[command(
        about = "Manage ordered data stores",
        before_help = super::routes::category_help("ordered")
    )]
    Ordered(super::routes::RouteArgs),
    #[command(
        about = "Manage queues and sorted memory maps",
        before_help = super::routes::category_help("memory")
    )]
    Memory(super::routes::RouteArgs),
    #[command(
        about = "Read or update the current universe",
        before_help = super::routes::category_help("universe")
    )]
    Universe(super::routes::RouteArgs),
    #[command(
        about = "Read or update the current place",
        before_help = super::routes::category_help("place")
    )]
    Place(super::routes::RouteArgs),
    #[command(
        about = "Manage user restrictions",
        before_help = super::routes::category_help("restriction")
    )]
    Restriction(super::routes::RouteArgs),
    #[command(
        about = "Manage universe secrets",
        before_help = super::routes::category_help("secret")
    )]
    Secret(super::routes::RouteArgs),
    #[command(
        about = "Send experience notifications",
        before_help = super::routes::category_help("notification")
    )]
    Notification(super::routes::RouteArgs),
    #[command(
        about = "Manage advertising campaigns",
        before_help = super::routes::category_help("advertising")
    )]
    Advertising(super::routes::RouteArgs),
    #[command(
        about = "Query experience analytics",
        before_help = super::routes::category_help("analytics")
    )]
    Analytics(super::routes::RouteArgs),
    #[command(
        about = "Generate user avatar thumbnails",
        before_help = super::routes::category_help("avatar")
    )]
    Avatar(super::routes::RouteArgs),
    #[command(
        about = "Manage experience badges",
        before_help = super::routes::category_help("badge")
    )]
    Badge(super::routes::RouteArgs),
    #[command(
        about = "Manage experience experiments",
        before_help = super::routes::category_help("experiment")
    )]
    Experiment(super::routes::RouteArgs),
    #[command(
        about = "Manage experience events",
        before_help = super::routes::category_help("event")
    )]
    Event(super::routes::RouteArgs),
    #[command(
        about = "Use Roblox generative services",
        before_help = super::routes::category_help("ai")
    )]
    Ai(super::routes::RouteArgs),
    #[command(
        about = "Manage matchmaking configuration",
        before_help = super::routes::category_help("matchmaking")
    )]
    Matchmaking(super::routes::RouteArgs),
    #[command(
        about = "Manage personalized thumbnails",
        before_help = super::routes::category_help("thumbnail")
    )]
    Thumbnail(super::routes::RouteArgs),
    #[command(
        about = "Read users, inventories, and subscriptions",
        before_help = super::routes::category_help("user")
    )]
    User(super::routes::RouteArgs),
    #[command(
        about = "Manage groups and memberships",
        before_help = super::routes::category_help("group")
    )]
    Group(super::routes::RouteArgs),
    #[command(
        about = "Manage localized experience content",
        before_help = super::routes::category_help("localization")
    )]
    Localization(super::routes::RouteArgs),
    #[command(
        about = "Manage followed experiences",
        before_help = super::routes::category_help("interaction")
    )]
    Interaction(super::routes::RouteArgs),
    #[command(
        about = "Manage Team Create",
        before_help = super::routes::category_help("team")
    )]
    Team(super::routes::RouteArgs),
    #[command(
        about = "Manage uploaded assets",
        before_help = super::routes::category_help("asset")
    )]
    Asset(super::routes::RouteArgs),
    #[command(
        name = "creator-store",
        about = "Manage Creator Store products",
        before_help = super::routes::category_help("creator-store")
    )]
    CreatorStore(super::routes::RouteArgs),
    #[command(
        about = "Manage game passes",
        before_help = super::routes::category_help("pass")
    )]
    Pass(super::routes::RouteArgs),
    #[command(
        about = "Manage developer products",
        before_help = super::routes::category_help("product")
    )]
    Product(super::products::ProductArgs),
    #[command(
        about = "Manage experience configuration repositories",
        before_help = super::routes::category_help("config")
    )]
    Config(super::routes::RouteArgs),
    #[command(
        about = "Run Open Cloud Luau tasks",
        before_help = super::routes::category_help("luau")
    )]
    Luau(super::routes::RouteArgs),
    #[command(
        about = "Manage live experience servers",
        before_help = super::routes::category_help("server")
    )]
    Server(super::servers::ServerArgs),
    #[command(about = "Call any Roblox Open Cloud endpoint")]
    Request(Box<OpenCloudRequestArgs>),
    #[command(
        about = "Send several requests at once, given as JSON",
        after_help = BATCH_HELP
    )]
    Batch(OpenCloudBatchArgs),
    #[command(about = "Upload images under an API key; `rbx iu` takes sounds and models too")]
    ImageUpload(ImageUploadArgs),
}

/// What developers call an Open Cloud job, and the words after `rbx oc` that
/// do it.
pub(crate) const JOBS: &[(&[&str], &[&str])] = &[
    (&["ban"], &["restriction", "ban"]),
    (&["unban"], &["restriction", "unban"]),
    (&["bans", "restrictions"], &["restriction"]),
    (
        &["message", "messages", "messaging"],
        &["universe", "message"],
    ),
    (&["version", "versions", "history"], &["place", "history"]),
    (&["places"], &["place", "list"]),
    (&["log", "logs"], &["server", "logs"]),
    (&["restart", "migrate"], &["universe", "migrate"]),
    (&["metrics"], &["analytics", "metrics"]),
    (&["player", "players", "servers"], &["server"]),
    (
        &[
            "datastore",
            "datastores",
            "data-store",
            "data-stores",
            "stores",
        ],
        &["data"],
    ),
    (
        &[
            "gamepass",
            "gamepasses",
            "game-pass",
            "game-passes",
            "passes",
        ],
        &["pass"],
    ),
    (
        &[
            "products",
            "devproduct",
            "devproducts",
            "developer-products",
        ],
        &["product"],
    ),
    (&["badges"], &["badge"]),
    (&["secrets"], &["secret"]),
    (&["events"], &["event"]),
    (&["experiments"], &["experiment"]),
    (&["users"], &["user"]),
    (&["groups"], &["group"]),
    (&["assets"], &["asset"]),
];

/// The refusal of an option no category knows, in the words of the operation
/// it was typed for.
pub(crate) fn no_option(category: &str, action: Option<&str>, option: &str) -> Option<String> {
    let action = super::routes::resolve_action(category, action).ok()?;
    let (usage, options) = super::routes::operation(category, action)?;
    Some(super::routes::no_option(&usage, option, &options))
}

#[derive(Args)]
struct KeyArgs {
    #[command(subcommand)]
    action: Option<KeyAction>,
}

#[derive(Subcommand)]
enum KeyAction {
    #[command(
        about = "Store a key read from stdin (hidden prompt on a terminal); the first key becomes the default"
    )]
    Add {
        #[arg(value_name = "NAME", help = "Name to store it under")]
        name: String,
    },
    #[command(about = "List stored keys without their secrets")]
    List,
    #[command(about = "Remove a stored key")]
    Remove {
        #[arg(value_name = "NAME", help = "Key to remove")]
        name: String,
    },
    #[command(about = "Make a stored key the default")]
    Use {
        #[arg(value_name = "NAME", help = "Key to use from now on")]
        name: String,
    },
}

#[derive(Args)]
struct GamesArgs {
    #[arg(
        value_name = "NAME",
        help = "Name, universe ID or place ID to look for"
    )]
    query: Option<String>,
}

#[derive(Args)]
struct FetchArgs {
    #[arg(
        value_name = "NAME",
        help = "Experience name; or pass --universe ID / --place-id ID"
    )]
    name: Option<String>,
    #[arg(short, long, value_name = "FILE", help = "Where to write the .rbxl")]
    output: Option<PathBuf>,
    #[arg(
        short = 'r',
        long = "project-root",
        value_name = "DIR",
        help = "Import the place into this project folder, creating it when missing"
    )]
    project_root: Option<PathBuf>,
    #[arg(
        long,
        value_name = "N",
        help = "Download this saved version instead of the current one (see `rbx oc place history`)"
    )]
    version: Option<u64>,
}

#[derive(Clone, Copy, ValueEnum)]
enum CloudMethod {
    Get,
    Head,
    Post,
    Put,
    Patch,
    Delete,
}

impl CloudMethod {
    fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Head => "HEAD",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }
}

const BATCH_HELP: &str = r#"The requests run one after the other, up to the first that fails:
  {"requests": [
    {"method": "GET", "path": "/cloud/v2/users/1"},
    {"method": "PATCH", "path": "/cloud/v2/universes/{universe}/places/{place}", "query": {"updateMask": "displayName"}, "body": {"displayName": "Lobby"}}
  ]}
A request also takes id, which its answer repeats, pathParams, form, files, headers, outputFile and timeoutSeconds."#;

#[derive(Args)]
struct OpenCloudRequestArgs {
    #[arg(help = "HTTP method", ignore_case = true)]
    method: CloudMethod,
    #[arg(
        help = "Path such as /cloud/v2/users/1, or a whole address; {universe} and {place} are those of the project"
    )]
    path: String,
    #[arg(
        help = "Fill {NAME} in the path",
        long = "param",
        value_name = "NAME=VALUE"
    )]
    path_params: Vec<String>,
    #[arg(help = "Add a query parameter", short, long, value_name = "NAME=VALUE")]
    query: Vec<String>,
    #[arg(
        help = "Set a JSON body field; dotted names nest, values parse as JSON",
        long,
        value_name = "NAME=VALUE"
    )]
    field: Vec<String>,
    #[arg(help = "Set a multipart form field", long, value_name = "NAME=VALUE")]
    form: Vec<String>,
    #[arg(
        help = "Set a multipart form field that is JSON",
        long = "json-part",
        value_name = "NAME=JSON"
    )]
    json_parts: Vec<String>,
    #[arg(
        help = "Set a field of a URL-encoded form",
        long = "url-field",
        value_name = "NAME=VALUE"
    )]
    url_encoded: Vec<String>,
    #[arg(help = "Attach a multipart file", long, value_name = "NAME=PATH")]
    file: Vec<String>,
    #[arg(help = "Send this file as the body", long, value_name = "PATH")]
    body_file: Option<PathBuf>,
    #[arg(
        help = "Override the body or multipart file media type",
        long,
        value_name = "MIME"
    )]
    content_type: Option<String>,
    #[arg(
        help = "Write the response to this file",
        short,
        long,
        value_name = "PATH"
    )]
    output: Option<PathBuf>,
    #[arg(help = "Add a request header", long, value_name = "NAME=VALUE")]
    header: Vec<String>,
    #[arg(
        help = "JSON body from this file, or - for stdin",
        short = 'J',
        long = "json",
        value_name = "FILE|-"
    )]
    json: Option<String>,
    #[arg(help = "Only change the resource when its etag matches", long)]
    if_match: Option<String>,
    #[arg(help = "Only answer when the etag is another one", long)]
    if_none_match: Option<String>,
}

#[derive(Args)]
struct OpenCloudBatchArgs {
    #[arg(
        help = "The requests, from this file or - for stdin",
        short = 'J',
        long = "json",
        value_name = "FILE|-"
    )]
    json: String,
}

#[derive(Args)]
struct ImageUploadArgs {
    #[arg(help = "Picture files", required = true, num_args = 1..)]
    images: Vec<String>,
    #[arg(help = "User that owns them", long, value_name = "ID")]
    user: Option<u64>,
    #[arg(help = "Group that owns them", long, value_name = "ID")]
    group: Option<u64>,
    #[arg(help = "Name on Roblox (default: the file's)", long)]
    name: Option<String>,
    #[arg(help = "Description on Roblox", long, default_value = "")]
    description: String,
    #[arg(
        help = "Seconds to wait for Roblox to finish the upload",
        long,
        default_value_t = 30.0
    )]
    wait_seconds: f64,
}

use std::ops::ControlFlow::{self, Break, Continue};
impl OpenCloudCommand {
    /// The category and arguments of a command that runs one route of the
    /// route table; any other command comes back as it was.
    fn into_route(self) -> ControlFlow<Self, (&'static str, RouteArgs)> {
        Continue(match self {
            Self::Data(route) => ("data", route),
            Self::Ordered(route) => ("ordered", route),
            Self::Memory(route) => ("memory", route),
            Self::Universe(route) => ("universe", route),
            Self::Place(route) => ("place", route),
            Self::Restriction(route) => ("restriction", route),
            Self::Secret(route) => ("secret", route),
            Self::Notification(route) => ("notification", route),
            Self::Advertising(route) => ("advertising", route),
            Self::Analytics(route) => ("analytics", route),
            Self::Avatar(route) => ("avatar", route),
            Self::Badge(route) => ("badge", route),
            Self::Experiment(route) => ("experiment", route),
            Self::Event(route) => ("event", route),
            Self::Ai(route) => ("ai", route),
            Self::Matchmaking(route) => ("matchmaking", route),
            Self::Thumbnail(route) => ("thumbnail", route),
            Self::User(route) => ("user", route),
            Self::Group(route) => ("group", route),
            Self::Localization(route) => ("localization", route),
            Self::Interaction(route) => ("interaction", route),
            Self::Team(route) => ("team", route),
            Self::Asset(route) => ("asset", route),
            Self::CreatorStore(route) => ("creator-store", route),
            Self::Pass(route) => ("pass", route),
            Self::Config(route) => ("config", route),
            Self::Luau(route) => ("luau", route),
            other => return Break(other),
        })
    }
}

impl OpenCloudArgs {
    /// Whether the command only reads from Roblox and prints the answer, so
    /// nothing a later command of a queue does can depend on it.
    pub(crate) fn reads_only(self) -> bool {
        match self.command.into_route() {
            Continue((category, route)) => super::routes::reads_only(category, &route),
            Break(OpenCloudCommand::Server(server)) => server.reads_only(),
            Break(OpenCloudCommand::Request(args)) => {
                args.output.is_none() && matches!(args.method, CloudMethod::Get | CloudMethod::Head)
            }
            Break(OpenCloudCommand::Product(product)) => {
                super::routes::reads_only("product", &product.route)
            }
            Break(OpenCloudCommand::Key(key)) => matches!(key.action, None | Some(KeyAction::List)),
            Break(command) => matches!(
                command,
                OpenCloudCommand::Routes(_) | OpenCloudCommand::Games(_)
            ),
        }
    }
}

pub(crate) fn run(args: OpenCloudArgs, project: Option<&Path>) -> Result<()> {
    let mut result = result(args, project)?;
    if app::output::compact_text_output() {
        // Open Cloud bodies carry null and empty members on every record.
        app::output::strip_empty(&mut result);
    }
    app::output::print_json_output(&result, false)
}

pub(super) fn result(args: OpenCloudArgs, project: Option<&Path>) -> Result<Value> {
    super::keys::select(args.key.clone());
    super::studio::offer(daemon_project_root(project));
    let (selected_universe, selected_place) =
        selector_ids(app::context::place_selector().as_deref());
    let universe = args.universe.or(selected_universe);
    let place_id = args.place_id.or(selected_place);
    let identity = || {
        let mut found = discover_identity(project, universe, place_id)?;
        found.game_id = found.game_id.or_else(|| open_universe(project));
        anyhow::Ok(found)
    };
    let key_env = args.key_env.clone();
    let oauth_env = args.oauth_env.clone();
    let anonymous = args.anonymous;
    let access = |identity| Access::new(identity, &key_env, oauth_env.as_deref(), anonymous);
    let explained = |error: anyhow::Error, selected: CloudIdentity, fetch: bool| {
        // No other key or place helps against a server that does not answer.
        let text = format!("{error:#}");
        let passing = [
            "HTTP 429",
            "HTTP 5",
            "cannot be reached",
            "The download from",
        ];
        if passing.iter().any(|sign| text.contains(sign)) {
            return error;
        }
        // Without a credential the error says itself what is missing.
        let Ok(credential) = super::transport::CloudAuth::from_env(
            anonymous,
            &key_env,
            oauth_env.as_deref(),
            "rbx oc key list",
        ) else {
            return error;
        };
        if matches!(credential, super::transport::CloudAuth::Studio) {
            return error;
        }
        let bound = config::try_load_project(project, None)
            .ok()
            .flatten()
            .map(|loaded| bound_studio_target(&loaded.root))
            .unwrap_or_default();
        let source = |selected: Option<i64>,
                      explicit: Option<i64>,
                      pin: Option<i64>,
                      stored: Option<i64>| {
            if selected.is_none() {
                "not supplied"
            } else if selected == explicit {
                "explicit"
            } else if selected == pin {
                "--place"
            } else if selected == stored {
                "project binding"
            } else {
                "experience"
            }
        };
        let label = |id: Option<i64>| id.map_or_else(|| "unspecified".into(), |id| id.to_string());
        let place = if fetch {
            String::new()
        } else {
            format!(
                "place {} ({}), ",
                label(selected.place_id),
                source(selected.place_id, args.place_id, selected_place, bound.1)
            )
        };
        anyhow::anyhow!(
            "{error:#}. Used {place}universe {} ({}), {}. Check `rbx oc key list` and select `--key NAME --universe ID --place-id ID`",
            label(selected.game_id),
            source(selected.game_id, args.universe, selected_universe, bound.0),
            credential.name()
        )
    };
    let native = |category, mut route: RouteArgs| {
        let action = super::routes::resolve_action(category, route.action.as_deref())?;
        route.action = Some(action.to_string());
        super::routes::check_options(category, action, &route, &[])?;
        if category == "universe" && action == "migrate" {
            let result = super::servers::migrate(&access(identity()?), &route)?;
            return match route.output {
                Some(path) => super::routes::write_output(&path, &result, false),
                None => Ok(result),
            };
        }
        let selected = identity()?;
        let result = super::routes::run(category, &access(selected), route, |_| {});
        // Without a place the error says itself what to pass.
        if category == "place" && action == "history" && selected.place_id.is_some() {
            result.map_err(|error| explained(error, selected, false))
        } else {
            result
        }
    };
    Ok(match args.command.into_route() {
        Continue((category, route)) => native(category, route)?,
        Break(OpenCloudCommand::Key(key)) => match key.action {
            None => {
                if anonymous || oauth_env.is_some() {
                    bail!("cloud key requires an API key");
                }
                if super::transport::keyless(&key_env) {
                    let universe = identity().ok().and_then(|found| found.game_id);
                    super::studio::permissions(universe)
                        .context("There is no API key (`rbx oc key add NAME` stores one)")?
                } else {
                    super::introspect_key(&key_env).map_err(cloud_error)?
                }
            }
            Some(KeyAction::Add { name }) => {
                let secret = super::keys::read_secret_from_stdin()?;
                super::keys::add(&name, &secret)?
            }
            Some(KeyAction::List) => {
                let mut stored = super::keys::list()?;
                if stored["keys"].as_array().is_some_and(Vec::is_empty) {
                    stored["note"] = json!(format!(
                        "no key is stored; `rbx oc key add NAME` stores one, and a key in {key_env} is used without that"
                    ));
                }
                stored
            }
            Some(KeyAction::Remove { name }) => super::keys::remove(&name)?,
            Some(KeyAction::Use { name }) => super::keys::set_default(&name)?,
        },
        Break(OpenCloudCommand::Games(games)) => {
            if anonymous || oauth_env.is_some() {
                bail!("cloud games requires an API key");
            }
            super::discovery::games_command(&key_env, games.query.as_deref(), project)?
        }
        Break(OpenCloudCommand::Fetch(fetch)) => {
            if anonymous {
                bail!("cloud fetch requires an API key");
            }
            let identity =
                fetch_identity(project, args.universe, args.place_id, fetch.name.as_deref())?;
            let root = fetch.project_root.clone();
            let named = fetch.name.is_some() || identity.place_id.or(identity.game_id).is_some();
            let mut fetched = super::discovery::fetch_command(
                identity,
                &key_env,
                oauth_env.as_deref(),
                super::discovery::FetchRequest {
                    name: fetch.name,
                    output: fetch.output,
                    project_root: fetch.project_root,
                    version: fetch.version,
                },
            )
            .map_err(|error| match named {
                true => explained(error, identity, true),
                false => error,
            })?;
            if let Some(root) = root {
                let file = PathBuf::from(fetched["file"].as_str().unwrap_or_default());
                super::discovery::import_into(&root, &file).with_context(|| {
                    format!("{} is downloaded but not imported", file.display())
                })?;
                fetched["projectRoot"] = json!(root);
                fetched["imported"] = json!(true);
            }
            fetched
        }
        Break(OpenCloudCommand::Routes(routes)) => super::routes::list(routes)?,
        Break(OpenCloudCommand::Server(server)) => {
            let server = super::servers::prepare(server)?;
            super::servers::run(&access(identity()?), server)?
        }
        Break(OpenCloudCommand::Request(request)) => request_command(
            identity()?,
            &args.key_env,
            args.oauth_env.as_deref(),
            args.anonymous,
            *request,
        )?,
        Break(OpenCloudCommand::Batch(batch)) => batch_command(
            identity()?,
            &args.key_env,
            args.oauth_env.as_deref(),
            args.anonymous,
            batch,
        )?,
        Break(OpenCloudCommand::Product(product)) => {
            super::products::run(&access(identity()?), product)?
        }
        Break(OpenCloudCommand::ImageUpload(upload)) => {
            if args.anonymous {
                bail!("Image upload requires API key or OAuth authentication");
            }
            if upload.user.is_some() == upload.group.is_some() {
                bail!("Image upload requires exactly one of --user ID or --group ID");
            }
            let root = config::project_or_current_folder(project)?;
            super::assets::upload(
                &root,
                &json!({
                    "images": upload.images,
                    "userId": upload.user,
                    "groupId": upload.group,
                    "name": upload.name,
                    "description": upload.description,
                    "keyEnv": args.key_env,
                    "oauthEnv": args.oauth_env,
                    "waitSeconds": upload.wait_seconds,
                    "via": "open-cloud",
                }),
                None,
            )
            .map_err(cloud_error)?
        }
        Break(_) => unreachable!("every other command is a route"),
    })
}

/// A numeric global `--place` (placeId or gameId:placeId) names the place
/// for Open Cloud the way `--place-id` does; an alias stays a project
/// selector.
fn selector_ids(selector: Option<&str>) -> (Option<i64>, Option<i64>) {
    let Some(selector) = selector.map(str::trim) else {
        return (None, None);
    };
    let positive = |text: &str| text.parse::<i64>().ok().filter(|id| *id > 0);
    match selector.split_once(':') {
        Some((game, place)) => match (positive(game), positive(place)) {
            (Some(game), Some(place)) => (Some(game), Some(place)),
            _ => (None, None),
        },
        None => (None, positive(selector)),
    }
}

fn fetch_identity(
    project: Option<&Path>,
    universe: Option<i64>,
    place_id: Option<i64>,
    name: Option<&str>,
) -> Result<CloudIdentity> {
    if name.is_some() || universe.is_some() || place_id.is_some() {
        return Ok(CloudIdentity {
            game_id: universe,
            place_id,
        });
    }
    let (universe, place) = selector_ids(app::context::place_selector().as_deref());
    discover_identity(project, universe, place)
}

pub(crate) fn discover_identity(
    project: Option<&Path>,
    universe: Option<i64>,
    place_id: Option<i64>,
) -> Result<CloudIdentity> {
    let mut identity = CloudIdentity {
        game_id: universe.filter(|id| *id > 0),
        place_id: place_id.filter(|id| *id > 0),
    };
    if identity.game_id.is_some() && identity.place_id.is_some() {
        return Ok(identity);
    }
    let root = config::project_or_current_folder(project)?;
    if identity.game_id.is_none() {
        identity.game_id = resolve_experience_game_id(&root)?;
    }
    if identity.place_id.is_none() {
        let selector = app::context::place_selector();
        identity.place_id = no_place_chosen(resolve_experience_place(&root, selector.as_deref()))?
            .and_then(|place| place.place_id);
    }
    if identity.game_id.is_none() || identity.place_id.is_none() {
        let bound = bound_studio_target(&root);
        identity.game_id = identity.game_id.or(bound.0);
        identity.place_id = identity.place_id.or(bound.1);
    }
    Ok(identity)
}

/// The place a single-place project is bound to in Studio, remembered by
/// `rbx so`/`sx` in `.renium/studio-target.json`, so Open Cloud commands run
/// against it without `--universe` and `--place-id`.
fn bound_studio_target(root: &Path) -> (Option<i64>, Option<i64>) {
    let path = root.join(".renium").join("studio-target.json");
    let Ok(bytes) = fs::read(&path) else {
        return (None, None);
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return (None, None);
    };
    let id = |key: &str| value.get(key).and_then(Value::as_i64).filter(|id| *id > 0);
    (id("gameId"), id("placeId"))
}

/// The experience of the place a connected Studio has open for this project,
/// asked for when neither the project nor its remembered place names one. The
/// question starts no daemon and opens no Studio.
fn open_universe(project: Option<&Path>) -> Option<i64> {
    let loaded = config::try_load_project(project, None).ok()??;
    let status = crate::daemon::try_scoped_daemon_control_request(
        op::STUDIO_STATUS,
        &loaded.root,
        json!({ "bridgeWaitSeconds": 0 }),
    );
    let status = status.ok()??;
    let mut studios = status["clients"].as_array()?.iter();
    studios.find_map(|studio| studio["gameId"].as_i64().filter(|id| *id > 0))
}

fn request_command(
    identity: CloudIdentity,
    key_env: &str,
    oauth_env: Option<&str>,
    anonymous: bool,
    args: OpenCloudRequestArgs,
) -> Result<Value> {
    if args.json.is_some() && !args.field.is_empty() {
        bail!("Use either --json or --field, not both");
    }
    if args.body_file.is_some() && (args.json.is_some() || !args.field.is_empty()) {
        bail!("Use either --body-file, --json, or --field");
    }
    let body = match args.json.as_deref() {
        Some(source) => Some(read_json(source)?),
        None if !args.field.is_empty() => Some(Value::Object(assignments(&args.field)?)),
        None => None,
    };
    let mut files = assignments(&args.file)?;
    absolutize_files(&mut files)?;
    let raw_file = args
        .body_file
        .map(|path| absolute_path(&path).display().to_string());
    let output_file = args
        .output
        .map(|path| absolute_path(&path).display().to_string());
    let request = json!({
        "method": args.method.as_str(),
        "path": args.path,
        "pathParams": assignments(&args.path_params)?,
        "query": assignments(&args.query)?,
        "body": body,
        "form": assignments(&args.form)?,
        "jsonParts": json_assignments(&args.json_parts)?,
        "urlEncoded": assignments(&args.url_encoded)?,
        "files": files,
        "rawFile": raw_file,
        "contentType": args.content_type,
        "outputFile": output_file,
        "headers": assignments(&args.header)?,
        "ifMatch": args.if_match,
        "ifNoneMatch": args.if_none_match,
    });
    execute_one(identity, key_env, oauth_env, anonymous, request).map_err(cloud_error)
}

fn batch_command(
    identity: CloudIdentity,
    key_env: &str,
    oauth_env: Option<&str>,
    anonymous: bool,
    args: OpenCloudBatchArgs,
) -> Result<Value> {
    let mut batch = read_json(&args.json)?;
    let object = batch
        .as_object_mut()
        .context("The batch is not as `rbx oc batch --help` shows it: the list stands in an object, as its requests")?;
    object
        .entry("keyEnv")
        .or_insert_with(|| Value::String(key_env.to_string()));
    if let Some(oauth_env) = oauth_env {
        object
            .entry("oauthEnv")
            .or_insert_with(|| Value::String(oauth_env.to_string()));
    }
    object.entry("anonymous").or_insert(Value::Bool(anonymous));
    execute_with_identity(identity, &batch).map_err(|Failure(mut error)| {
        let detail = error.d.as_mut().and_then(Value::as_object_mut);
        let answers = detail.and_then(|detail| detail.remove("responses"));
        error.d = error.d.filter(|detail| *detail != json!({}));
        let error = cloud_error(Failure(error));
        match answers {
            Some(answers) if answers != json!([]) => {
                anyhow::anyhow!("{error}\nThe requests before it went through: {answers}")
            }
            _ => error,
        }
    })
}

pub(crate) fn cloud_error(failure: Failure) -> anyhow::Error {
    super::transport::cloud_failure_error(failure)
}

fn read_json(source: &str) -> Result<Value> {
    let text = if source == "-" {
        crate::app::context::read_stdin_to_string()?
    } else {
        fs::read_to_string(source).with_context(|| format!("Failed to read {source}"))?
    };
    serde_json::from_str(&text).with_context(|| format!("Invalid JSON in {source}"))
}

fn json_assignments(values: &[String]) -> Result<Map<String, Value>> {
    values
        .iter()
        .map(|assignment| {
            let (name, value) = assignment
                .split_once('=')
                .with_context(|| format!("Expected NAME=JSON, got '{assignment}'"))?;
            if name.is_empty() {
                bail!("Assignment names cannot be empty");
            }
            let value = serde_json::from_str(value)
                .with_context(|| format!("Invalid JSON for multipart field {name}"))?;
            Ok((name.to_string(), value))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_fetch_ids_do_not_inherit_a_bound_place() {
        let root = crate::tests::support::temp_dir("fetch-explicit-universe");
        fs::create_dir_all(root.join(".renium")).unwrap();
        let project = root.join("renium.project.jsonc");
        fs::write(&project, r#"{"schemaVersion":1}"#).unwrap();
        fs::write(
            root.join(".renium/studio-target.json"),
            r#"{"gameId":10,"placeId":20}"#,
        )
        .unwrap();
        let universe = fetch_identity(Some(&project), Some(30), None, None).unwrap();
        assert_eq!(universe.game_id, Some(30));
        assert_eq!(universe.place_id, None);
        let place = fetch_identity(Some(&project), None, Some(40), None).unwrap();
        assert_eq!(place.place_id, Some(40));
        assert_eq!(place.game_id, None);
        let named = fetch_identity(Some(&project), None, None, Some("Other")).unwrap();
        assert_eq!(named.place_id, None);
        for place in [None, Some(20)] {
            let bound = discover_identity(Some(&project), None, place).unwrap();
            assert_eq!((bound.game_id, bound.place_id), (Some(10), Some(20)));
        }
        let half = discover_identity(Some(&project), Some(30), None).unwrap();
        assert_eq!((half.game_id, half.place_id), (Some(30), Some(20)));
        // Both ids need no project at all.
        let nowhere = root.join("none/renium.project.jsonc");
        let given = discover_identity(Some(&nowhere), Some(30), Some(40)).unwrap();
        assert_eq!((given.game_id, given.place_id), (Some(30), Some(40)));
        fs::write(root.join(".renium/studio-target.json"), "{}").unwrap();
        crate::daemon::TEST_DAEMON.set(Some(|operation, _| {
            assert_eq!(operation, op::STUDIO_STATUS);
            json!({ "clients": [{ "role": "edit", "gameId": 77 }] })
        }));
        assert_eq!(open_universe(Some(&project)), Some(77));
        crate::daemon::TEST_DAEMON.set(None);
        // A place that is given lies in the game of the project.
        fs::write(
            root.join("renium.experience.json"),
            r#"{"gameId":50,"places":{"lobby":{"placeId":60,"root":"lobby"}}}"#,
        )
        .unwrap();
        let lobby = root.join("lobby/renium.project.jsonc");
        fs::create_dir(root.join("lobby")).unwrap();
        fs::copy(&project, &lobby).unwrap();
        let given = discover_identity(Some(&lobby), None, Some(70)).unwrap();
        assert_eq!((given.game_id, given.place_id), (Some(50), Some(70)));
    }

    #[test]
    fn an_experience_names_its_universe_before_a_place_is_chosen() {
        let root = crate::tests::support::temp_dir("identity-experience");
        let places = ["hub", "arena"].map(|alias| {
            fs::create_dir_all(root.join("places").join(alias)).unwrap();
            let id = alias.len();
            (
                alias.to_string(),
                json!({ "root": format!("places/{alias}"), "placeId": id }),
            )
        });
        let places = Value::Object(places.into_iter().collect());
        let manifest = json!({ "gameId": 10, "places": places }).to_string();
        fs::write(root.join("renium.experience.json"), manifest).unwrap();
        let found = discover_identity(Some(&root), None, None).unwrap();
        assert_eq!((found.game_id, found.place_id), (Some(10), None));
        let named = discover_identity(Some(&root), Some(30), None).unwrap();
        assert_eq!(named.game_id, Some(30));
    }
}
