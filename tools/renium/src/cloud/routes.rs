use std::path::Path;
use std::sync::OnceLock;

use anyhow::{Context, Result, bail};
use clap::Args;
use serde_json::{Map, Value, json};

use super::command::{JOBS, cloud_error};
use super::paging::{PAGE_SIZE, Pager, Plan};
use super::parameters::{
    absolutize_files, assignment, assignments, merge_assignments, parse_value,
};
use super::transport::{execute_authorized, is_public, placeholder_hint};
use super::{CloudAuth, CloudIdentity, agent, read_response};
use crate::system::files::{absolutize_for_daemon as absolute_path, atomic_write_file};

pub(super) mod analysis;

#[derive(Args, Clone, Default)]
pub(super) struct RouteArgs {
    #[command(flatten)]
    pub(super) analysis: analysis::Options,
    #[arg(help = "Operation to run (listed above)")]
    pub(super) action: Option<String>,
    #[arg(value_name = "VALUE", help = "The operation's values, in order")]
    pub(super) values: Vec<String>,
    #[arg(short, long, value_name = "NAME=VALUE", help = "Add a query parameter")]
    pub(super) query: Vec<String>,
    #[arg(
        short,
        long,
        value_name = "NAME=VALUE",
        help = "Set a JSON body field; dotted names nest, values parse as JSON"
    )]
    pub(super) field: Vec<String>,
    #[arg(long, value_name = "NAME=VALUE", help = "Set a multipart form field")]
    pub(super) form: Vec<String>,
    #[arg(long, value_name = "NAME=PATH", help = "Attach a multipart file")]
    pub(super) file: Vec<String>,
    #[arg(
        long,
        value_name = "MIME",
        help = "Override the body or multipart file media type"
    )]
    pub(super) content_type: Option<String>,
    #[arg(long, help = "Data store scope (default global)")]
    pub(super) scope: Option<String>,
    #[arg(short, long, value_name = "N", help = "Items to return in total")]
    pub(super) limit: Option<u32>,
    #[arg(long, value_name = "TOKEN", help = "Start from this page token")]
    pub(super) cursor: Option<String>,
    #[arg(long, help = "Follow page tokens to the last page")]
    pub(super) all: bool,
    #[arg(
        long,
        value_name = "N",
        conflicts_with = "all",
        help = "Fetch at most N pages"
    )]
    pub(super) pages: Option<std::num::NonZeroUsize>,
    #[arg(
        long,
        value_name = "EXPRESSION",
        help = "Keep what an expression says; the operations above that take one show it"
    )]
    pub(super) filter: Option<String>,
    #[arg(long, help = "Only change the resource when its etag matches")]
    pub(super) if_match: Option<String>,
    #[arg(
        short,
        long,
        value_name = "PATH",
        help = "Write the response to this file"
    )]
    pub(super) output: Option<String>,
    #[arg(long, help = "Wait for an async operation or Luau task to complete")]
    pub(super) wait: bool,
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = 120.0,
        help = "Maximum seconds to wait with --wait"
    )]
    pub(super) wait_timeout: f64,
}

#[derive(Args, Default)]
pub(super) struct RoutesArgs {
    #[arg(help = "Only the operations of this command, such as data")]
    category: Option<String>,
}

#[derive(Clone, Copy)]
enum Target {
    Path(&'static str),
    Query(&'static str),
    /// Words joined to the `--filter`, with `{}` for the value.
    Filter(&'static str),
    Body(&'static str),
    /// A body field that keeps the type its value has as JSON.
    TypedBody(&'static str),
    BodyList(&'static str),
    RootBody,
    Form(&'static str),
    File(&'static str),
    RawFile,
    PathBody {
        parameter: &'static str,
        field: &'static str,
        prefix: &'static str,
    },
    AssetVersion {
        asset_parameter: &'static str,
        field: &'static str,
    },
}

#[derive(Clone, Copy)]
enum BodyMode {
    None,
    Json(Option<&'static str>),
    Multipart(Option<&'static str>),
    Raw(&'static str),
}

#[derive(Clone, Copy)]
struct Operand {
    label: &'static str,
    target: Target,
}

#[derive(Clone, Copy)]
struct Preset {
    target: Target,
    value: &'static str,
}

struct Route {
    category: &'static str,
    action: &'static str,
    method: &'static str,
    path: &'static str,
    operands: &'static [Operand],
    presets: &'static [Preset],
    limit: Option<&'static str>,
    cursor: Option<&'static str>,
    /// The most items the operation puts on one page.
    page: u32,
    /// An example of the filter the operation takes, when it takes one.
    filter: Option<&'static str>,
    body_mode: BodyMode,
}

impl Operand {
    fn optional(&self) -> bool {
        self.label.starts_with('[')
    }

    /// Whether the value is a user, whom a name says as well as an ID.
    fn user(&self) -> bool {
        self.label.trim_matches(['[', ']']) == "USER"
    }
}

struct RequestParts {
    path: Map<String, Value>,
    query: Map<String, Value>,
    body: Map<String, Value>,
    root_body: Option<Value>,
    filter: Option<String>,
    form: Map<String, Value>,
    files: Map<String, Value>,
    raw_file: Option<String>,
}

const fn path(label: &'static str, name: &'static str) -> Operand {
    Operand {
        label,
        target: Target::Path(name),
    }
}

const fn query(label: &'static str, name: &'static str) -> Operand {
    Operand {
        label,
        target: Target::Query(name),
    }
}

const fn filter(label: &'static str, words: &'static str) -> Operand {
    Operand {
        label,
        target: Target::Filter(words),
    }
}

const fn body(label: &'static str, name: &'static str) -> Operand {
    Operand {
        label,
        target: Target::Body(name),
    }
}

const fn typed(label: &'static str, name: &'static str) -> Operand {
    Operand {
        label,
        target: Target::TypedBody(name),
    }
}

const fn body_list(label: &'static str, name: &'static str) -> Operand {
    Operand {
        label,
        target: Target::BodyList(name),
    }
}

const fn root_body(label: &'static str) -> Operand {
    Operand {
        label,
        target: Target::RootBody,
    }
}

const fn form(label: &'static str, name: &'static str) -> Operand {
    Operand {
        label,
        target: Target::Form(name),
    }
}

const fn file(label: &'static str, name: &'static str) -> Operand {
    Operand {
        label,
        target: Target::File(name),
    }
}

const fn raw_file(label: &'static str) -> Operand {
    Operand {
        label,
        target: Target::RawFile,
    }
}

const fn path_body(
    label: &'static str,
    parameter: &'static str,
    field: &'static str,
    prefix: &'static str,
) -> Operand {
    Operand {
        label,
        target: Target::PathBody {
            parameter,
            field,
            prefix,
        },
    }
}

const fn asset_version_form(
    label: &'static str,
    asset_parameter: &'static str,
    field: &'static str,
) -> Operand {
    Operand {
        label,
        target: Target::AssetVersion {
            asset_parameter,
            field,
        },
    }
}

const fn q(name: &'static str, value: &'static str) -> Preset {
    Preset {
        target: Target::Query(name),
        value,
    }
}

const fn b(name: &'static str, value: &'static str) -> Preset {
    Preset {
        target: Target::TypedBody(name),
        value,
    }
}

/// `filter EXAMPLE` before an operation that takes a filter, `pages N` before
/// one whose pages hold less than the usual.
macro_rules! route {
    (filter $example:literal, $($route:tt)*) => {
        Route { filter: Some($example), ..route!($($route)*) }
    };
    (pages $size:literal, $($route:tt)*) => {
        Route { page: $size, ..route!($($route)*) }
    };
    (@make $category:literal, $action:literal, $method:literal, $path:literal, [$($operand:expr),*], [$($preset:expr),*], $limit:expr, $cursor:expr, $body_mode:expr) => {
        Route {
            category: $category,
            action: $action,
            method: $method,
            path: $path,
            operands: &[$($operand),*],
            presets: &[$($preset),*],
            limit: $limit,
            cursor: $cursor,
            page: PAGE_SIZE,
            filter: None,
            body_mode: $body_mode,
        }
    };
    ($category:literal, $action:literal, $method:literal, $path:literal) => {
        route!(@make $category, $action, $method, $path, [], [], None, None, BodyMode::Json(None))
    };
    ($category:literal, $action:literal, $method:literal, $path:literal, [$($operand:expr),* $(,)?]) => {
        route!(@make $category, $action, $method, $path, [$($operand),*], [], None, None, BodyMode::Json(None))
    };
    ($category:literal, $action:literal, $method:literal, $path:literal, [$($operand:expr),* $(,)?], presets [$($preset:expr),* $(,)?]) => {
        route!(@make $category, $action, $method, $path, [$($operand),*], [$($preset),*], None, None, BodyMode::Json(None))
    };
    ($category:literal, $action:literal, $method:literal, $path:literal, page $limit:literal, $cursor:literal) => {
        route!(@make $category, $action, $method, $path, [], [], Some($limit), Some($cursor), BodyMode::Json(None))
    };
    ($category:literal, $action:literal, $method:literal, $path:literal, [$($operand:expr),* $(,)?], page $limit:literal, $cursor:literal) => {
        route!(@make $category, $action, $method, $path, [$($operand),*], [], Some($limit), Some($cursor), BodyMode::Json(None))
    };
    ($category:literal, $action:literal, $method:literal, $path:literal, limit $limit:literal) => {
        route!(@make $category, $action, $method, $path, [], [], Some($limit), None, BodyMode::Json(None))
    };
    ($category:literal, $action:literal, $method:literal, $path:literal, [$($operand:expr),* $(,)?], limit $limit:literal) => {
        route!(@make $category, $action, $method, $path, [$($operand),*], [], Some($limit), None, BodyMode::Json(None))
    };
    ($category:literal, $action:literal, $method:literal, $path:literal, cursor $cursor:literal) => {
        route!(@make $category, $action, $method, $path, [], [], None, Some($cursor), BodyMode::Json(None))
    };
    ($category:literal, $action:literal, $method:literal, $path:literal, [$($operand:expr),* $(,)?], cursor $cursor:literal) => {
        route!(@make $category, $action, $method, $path, [$($operand),*], [], None, Some($cursor), BodyMode::Json(None))
    };
    ($category:literal, $action:literal, $method:literal, $path:literal, multipart) => {
        route!(@make $category, $action, $method, $path, [], [], None, None, BodyMode::Multipart(None))
    };
    ($category:literal, $action:literal, $method:literal, $path:literal, [$($operand:expr),* $(,)?], multipart) => {
        route!(@make $category, $action, $method, $path, [$($operand),*], [], None, None, BodyMode::Multipart(None))
    };
    ($category:literal, $action:literal, $method:literal, $path:literal, [$($operand:expr),* $(,)?], multipart $part:literal) => {
        route!(@make $category, $action, $method, $path, [$($operand),*], [], None, None, BodyMode::Multipart(Some($part)))
    };
    ($category:literal, $action:literal, $method:literal, $path:literal, [$($operand:expr),* $(,)?], json $content_type:literal) => {
        route!(@make $category, $action, $method, $path, [$($operand),*], [], None, None, BodyMode::Json(Some($content_type)))
    };
    ($category:literal, $action:literal, $method:literal, $path:literal, no_body) => {
        route!(@make $category, $action, $method, $path, [], [], None, None, BodyMode::None)
    };
    ($category:literal, $action:literal, $method:literal, $path:literal, [$($operand:expr),* $(,)?], no_body) => {
        route!(@make $category, $action, $method, $path, [$($operand),*], [], None, None, BodyMode::None)
    };
    ($category:literal, $action:literal, $method:literal, $path:literal, [$($operand:expr),* $(,)?], raw $content_type:literal) => {
        route!(@make $category, $action, $method, $path, [$($operand),*], [], None, None, BodyMode::Raw($content_type))
    };
    ($category:literal, $action:literal, $method:literal, $path:literal, [$($operand:expr),* $(,)?], presets [$($preset:expr),* $(,)?], raw $content_type:literal) => {
        route!(@make $category, $action, $method, $path, [$($operand),*], [$($preset),*], None, None, BodyMode::Raw($content_type))
    };
}

static ROUTES: &[Route] = &[
    route!(filter r#"id.startsWith("Play")"#, "data", "stores", "GET", "/cloud/v2/universes/{universe}/data-stores", page "maxPageSize", "pageToken"),
    route!(
        "data",
        "delete-store",
        "DELETE",
        "/cloud/v2/universes/{universe}/data-stores/{data_store_id}",
        [path("STORE", "data_store_id")]
    ),
    route!(filter r#"id.startsWith("global/123")"#, "data", "entries", "GET", "/cloud/v2/universes/{universe}/data-stores/{data_store_id}/scopes/{scope_id}/entries", [path("STORE", "data_store_id")], page "maxPageSize", "pageToken"),
    route!(
        "data",
        "create",
        "POST",
        "/cloud/v2/universes/{universe}/data-stores/{data_store_id}/scopes/{scope_id}/entries",
        [
            path("STORE", "data_store_id"),
            query("KEY", "id"),
            typed("VALUE", "value")
        ]
    ),
    route!(
        "data",
        "get",
        "GET",
        "/cloud/v2/universes/{universe}/data-stores/{data_store_id}/scopes/{scope_id}/entries/{entry_id}",
        [path("STORE", "data_store_id"), path("KEY", "entry_id")]
    ),
    route!(
        "data",
        "update",
        "PATCH",
        "/cloud/v2/universes/{universe}/data-stores/{data_store_id}/scopes/{scope_id}/entries/{entry_id}",
        [
            path("STORE", "data_store_id"),
            path("KEY", "entry_id"),
            typed("VALUE", "value")
        ]
    ),
    route!(
        "data",
        "upsert",
        "PATCH",
        "/cloud/v2/universes/{universe}/data-stores/{data_store_id}/scopes/{scope_id}/entries/{entry_id}",
        [
            path("STORE", "data_store_id"),
            path("KEY", "entry_id"),
            typed("VALUE", "value")
        ],
        presets[q("allowMissing", "true")]
    ),
    route!(
        "data",
        "delete",
        "DELETE",
        "/cloud/v2/universes/{universe}/data-stores/{data_store_id}/scopes/{scope_id}/entries/{entry_id}",
        [path("STORE", "data_store_id"), path("KEY", "entry_id")]
    ),
    route!(
        "data",
        "increment",
        "POST",
        "/cloud/v2/universes/{universe}/data-stores/{data_store_id}/scopes/{scope_id}/entries/{entry_id}:increment",
        [
            path("STORE", "data_store_id"),
            path("KEY", "entry_id"),
            typed("AMOUNT", "amount")
        ]
    ),
    route!(filter "revision_create_time >= 2026-01-01T00:00:00Z", "data", "revisions", "GET", "/cloud/v2/universes/{universe}/data-stores/{data_store_id}/scopes/{scope_id}/entries/{entry_id}:listRevisions", [path("STORE", "data_store_id"), path("KEY", "entry_id")], page "maxPageSize", "pageToken"),
    route!(
        "data",
        "undelete",
        "POST",
        "/cloud/v2/universes/{universe}/data-stores/{data_store_id}:undelete",
        [path("STORE", "data_store_id")]
    ),
    route!(
        "data",
        "snapshot",
        "POST",
        "/cloud/v2/universes/{universe}/data-stores:snapshot"
    ),
    route!(filter "entry >= 10 && entry <= 30", "ordered", "list", "GET", "/cloud/v2/universes/{universe}/ordered-data-stores/{ordered_data_store_id}/scopes/{scope_id}/entries", [path("STORE", "ordered_data_store_id")], page "maxPageSize", "pageToken"),
    route!(
        "ordered",
        "create",
        "POST",
        "/cloud/v2/universes/{universe}/ordered-data-stores/{ordered_data_store_id}/scopes/{scope_id}/entries",
        [
            path("STORE", "ordered_data_store_id"),
            query("KEY", "id"),
            typed("VALUE", "value")
        ]
    ),
    route!(
        "ordered",
        "get",
        "GET",
        "/cloud/v2/universes/{universe}/ordered-data-stores/{ordered_data_store_id}/scopes/{scope_id}/entries/{entry_id}",
        [
            path("STORE", "ordered_data_store_id"),
            path("KEY", "entry_id")
        ]
    ),
    route!(
        "ordered",
        "update",
        "PATCH",
        "/cloud/v2/universes/{universe}/ordered-data-stores/{ordered_data_store_id}/scopes/{scope_id}/entries/{entry_id}",
        [
            path("STORE", "ordered_data_store_id"),
            path("KEY", "entry_id"),
            typed("VALUE", "value")
        ]
    ),
    route!(
        "ordered",
        "upsert",
        "PATCH",
        "/cloud/v2/universes/{universe}/ordered-data-stores/{ordered_data_store_id}/scopes/{scope_id}/entries/{entry_id}",
        [
            path("STORE", "ordered_data_store_id"),
            path("KEY", "entry_id"),
            typed("VALUE", "value")
        ],
        presets[q("allowMissing", "true")]
    ),
    route!(
        "ordered",
        "delete",
        "DELETE",
        "/cloud/v2/universes/{universe}/ordered-data-stores/{ordered_data_store_id}/scopes/{scope_id}/entries/{entry_id}",
        [
            path("STORE", "ordered_data_store_id"),
            path("KEY", "entry_id")
        ]
    ),
    route!(
        "ordered",
        "increment",
        "POST",
        "/cloud/v2/universes/{universe}/ordered-data-stores/{ordered_data_store_id}/scopes/{scope_id}/entries/{entry_id}:increment",
        [
            path("STORE", "ordered_data_store_id"),
            path("KEY", "entry_id"),
            typed("AMOUNT", "amount")
        ]
    ),
    route!(
        "memory",
        "operation",
        "GET",
        "/cloud/v2/universes/{universe}/memory-store/operations/{operation_id}",
        [path("OPERATION", "operation_id")]
    ),
    route!(
        "memory",
        "queue-add",
        "POST",
        "/cloud/v2/universes/{universe}/memory-store/queues/{queue_id}/items",
        [path("QUEUE", "queue_id"), typed("VALUE", "data")]
    ),
    route!("memory", "queue-read", "GET", "/cloud/v2/universes/{universe}/memory-store/queues/{queue_id}/items:read", [path("QUEUE", "queue_id")], limit "count"),
    route!(
        "memory",
        "queue-discard",
        "POST",
        "/cloud/v2/universes/{universe}/memory-store/queues/{queue_id}/items:discard",
        [path("QUEUE", "queue_id"), body("READ_ID", "readId")]
    ),
    route!(filter r#"id > "key-001" && id < "key-100""#, "memory", "sorted-list", "GET", "/cloud/v2/universes/{universe}/memory-store/sorted-maps/{sorted_map_id}/items", [path("MAP", "sorted_map_id")], page "maxPageSize", "pageToken"),
    route!(
        "memory",
        "sorted-create",
        "POST",
        "/cloud/v2/universes/{universe}/memory-store/sorted-maps/{sorted_map_id}/items",
        [
            path("MAP", "sorted_map_id"),
            query("KEY", "id"),
            typed("VALUE", "value")
        ]
    ),
    route!(
        "memory",
        "sorted-get",
        "GET",
        "/cloud/v2/universes/{universe}/memory-store/sorted-maps/{sorted_map_id}/items/{item_id}",
        [path("MAP", "sorted_map_id"), path("KEY", "item_id")]
    ),
    route!(
        "memory",
        "sorted-update",
        "PATCH",
        "/cloud/v2/universes/{universe}/memory-store/sorted-maps/{sorted_map_id}/items/{item_id}",
        [
            path("MAP", "sorted_map_id"),
            path("KEY", "item_id"),
            typed("VALUE", "value")
        ]
    ),
    route!(
        "memory",
        "sorted-upsert",
        "PATCH",
        "/cloud/v2/universes/{universe}/memory-store/sorted-maps/{sorted_map_id}/items/{item_id}",
        [
            path("MAP", "sorted_map_id"),
            path("KEY", "item_id"),
            typed("VALUE", "value")
        ],
        presets[q("allowMissing", "true")]
    ),
    route!(
        "memory",
        "sorted-delete",
        "DELETE",
        "/cloud/v2/universes/{universe}/memory-store/sorted-maps/{sorted_map_id}/items/{item_id}",
        [path("MAP", "sorted_map_id"), path("KEY", "item_id")]
    ),
    route!(
        "memory",
        "flush",
        "POST",
        "/cloud/v2/universes/{universe}/memory-store:flush"
    ),
    route!("universe", "get", "GET", "/cloud/v2/universes/{universe}"),
    route!(
        "universe",
        "update",
        "PATCH",
        "/cloud/v2/universes/{universe}"
    ),
    route!(
        "universe",
        "message",
        "POST",
        "/cloud/v2/universes/{universe}:publishMessage",
        [body("TOPIC", "topic"), body("MESSAGE", "message")]
    ),
    route!(
        "universe",
        "restart",
        "POST",
        "/cloud/v2/universes/{universe}:restartServers"
    ),
    route!(
        "universe",
        "activate",
        "POST",
        "/legacy-develop/v1/universes/{universe}/activate"
    ),
    route!(
        "universe",
        "deactivate",
        "POST",
        "/legacy-develop/v1/universes/{universe}/deactivate"
    ),
    route!(
        "universe",
        "permissions",
        "GET",
        "/legacy-develop/v1/universes/{universe}/permissions"
    ),
    route!(
        "universe",
        "permissions-many",
        "GET",
        "/legacy-develop/v1/universes/multiget/permissions",
        [query("UNIVERSES", "ids")]
    ),
    route!("place", "list", "GET", "https://develop.roblox.com/v1/universes/{universe}/places", page "limit", "cursor"),
    route!(
        "place",
        "get",
        "GET",
        "/cloud/v2/universes/{universe}/places/{place}"
    ),
    route!(
        "place",
        "update",
        "PATCH",
        "/cloud/v2/universes/{universe}/places/{place}"
    ),
    route!(
        "place",
        "publish",
        "POST",
        "/universes/v1/{universe}/places/{place}/versions",
        [raw_file("FILE")],
        presets [q("versionType", "Published")],
        raw "application/octet-stream"
    ),
    route!(
        "place",
        "contributors",
        "GET",
        "/place-version-history-api/v1/{place}/contributors",
        [],
        page "pageSize", "cursor"
    ),
    route!(
        "place",
        "history",
        "GET",
        "/place-version-history-api/v1/{place}/history",
        [],
        page "pageSize", "cursor"
    ),
    route!(
        "place",
        "version-note",
        "POST",
        "/place-version-history-api/v1/{place}/version/{version}/notes",
        [path("VERSION", "version")]
    ),
    route!(
        "place",
        "instance-get",
        "GET",
        "/cloud/v2/universes/{universe}/places/{place}/instances/{instance_id}",
        [path("INSTANCE", "instance_id")]
    ),
    route!(
        "place",
        "instance-update",
        "PATCH",
        "/cloud/v2/universes/{universe}/places/{place}/instances/{instance_id}",
        [path("INSTANCE", "instance_id")]
    ),
    route!(
        "place",
        "instance-operation",
        "GET",
        "/cloud/v2/universes/{universe}/places/{place}/instances/{instance_id}/operations/{operation_id}",
        [
            path("INSTANCE", "instance_id"),
            path("OPERATION", "operation_id")
        ]
    ),
    route!("place", "instance-children", "GET", "/cloud/v2/universes/{universe}/places/{place}/instances/{instance_id}:listChildren", [path("INSTANCE", "instance_id")], page "maxPageSize", "pageToken"),
    route!("restriction", "list", "GET", "/cloud/v2/universes/{universe}/user-restrictions", page "maxPageSize", "pageToken"),
    route!(
        "restriction",
        "get",
        "GET",
        "/cloud/v2/universes/{universe}/user-restrictions/{user_restriction_id}",
        [path("USER", "user_restriction_id")]
    ),
    route!(
        "restriction",
        "ban",
        "PATCH",
        "/cloud/v2/universes/{universe}/user-restrictions/{user_restriction_id}",
        [
            path_body("USER", "user_restriction_id", "user", "users/"),
            body("REASON", "gameJoinRestriction.displayReason")
        ],
        presets[b("gameJoinRestriction.active", "true")]
    ),
    route!(
        "restriction",
        "unban",
        "PATCH",
        "/cloud/v2/universes/{universe}/user-restrictions/{user_restriction_id}",
        [path_body("USER", "user_restriction_id", "user", "users/")],
        presets[b("gameJoinRestriction.active", "false")]
    ),
    route!(filter "user == 'users/1' && place == 'places/2'", "restriction", "logs", "GET", "/cloud/v2/universes/{universe}/user-restrictions:listLogs", [filter("[USER]", "user == 'users/{}'")], page "maxPageSize", "pageToken"),
    route!("restriction", "place-list", "GET", "/cloud/v2/universes/{universe}/places/{place}/user-restrictions", page "maxPageSize", "pageToken"),
    route!(
        "restriction",
        "place-get",
        "GET",
        "/cloud/v2/universes/{universe}/places/{place}/user-restrictions/{user_restriction_id}",
        [path("USER", "user_restriction_id")]
    ),
    route!(
        "restriction",
        "place-ban",
        "PATCH",
        "/cloud/v2/universes/{universe}/places/{place}/user-restrictions/{user_restriction_id}",
        [
            path_body("USER", "user_restriction_id", "user", "users/"),
            body("REASON", "gameJoinRestriction.displayReason")
        ],
        presets[b("gameJoinRestriction.active", "true")]
    ),
    route!(
        "restriction",
        "place-unban",
        "PATCH",
        "/cloud/v2/universes/{universe}/places/{place}/user-restrictions/{user_restriction_id}",
        [path_body("USER", "user_restriction_id", "user", "users/")],
        presets[b("gameJoinRestriction.active", "false")]
    ),
    route!("secret", "list", "GET", "/cloud/v2/universes/{universe}/secrets", page "limit", "cursor"),
    route!(
        "secret",
        "public-key",
        "GET",
        "/cloud/v2/universes/{universe}/secrets/public-key"
    ),
    route!(
        "secret",
        "create",
        "POST",
        "/cloud/v2/universes/{universe}/secrets",
        [
            body("ID", "id"),
            body("ENCRYPTED", "secret"),
            body("KEY_ID", "key_id"),
            body("DOMAIN", "domain")
        ]
    ),
    route!(
        "secret",
        "update",
        "PATCH",
        "/cloud/v2/universes/{universe}/secrets/{secretId}",
        [
            path("ID", "secretId"),
            body("ENCRYPTED", "secret"),
            body("KEY_ID", "key_id"),
            body("DOMAIN", "domain")
        ]
    ),
    route!(
        "secret",
        "delete",
        "DELETE",
        "/cloud/v2/universes/{universe}/secrets/{secretId}",
        [path("ID", "secretId")]
    ),
    route!(
        "notification",
        "send",
        "POST",
        "/cloud/v2/users/{user_id}/notifications",
        [
            path("USER", "user_id"),
            body("MESSAGE_ID", "payload.messageId")
        ]
    ),
    route!(
        "advertising",
        "universes",
        "GET",
        "/ads-management/v1/advertisable-universes"
    ),
    route!(
        "advertising",
        "billing",
        "GET",
        "/ads-management/v1/billing-accounts",
        page "maxPageSize", "pageToken"
    ),
    route!(
        "advertising",
        "billing-get",
        "GET",
        "/ads-management/v1/billing-accounts/{id}",
        [path("ACCOUNT", "id")]
    ),
    route!(
        "advertising",
        "options",
        "GET",
        "/ads-management/v1/campaign-options"
    ),
    route!(
        "advertising",
        "campaigns",
        "GET",
        "/ads-management/v1/campaigns",
        page "maxPageSize", "pageToken"
    ),
    route!(
        "advertising",
        "campaign-create",
        "POST",
        "/ads-management/v1/campaigns"
    ),
    route!(
        "advertising",
        "campaign-get",
        "GET",
        "/ads-management/v1/campaigns/{id}",
        [path("CAMPAIGN", "id")]
    ),
    route!(
        "advertising",
        "campaign-update",
        "PATCH",
        "/ads-management/v1/campaigns/{id}",
        [path("CAMPAIGN", "id")]
    ),
    route!(
        "advertising",
        "campaign-status",
        "POST",
        "/ads-management/v1/campaigns:batchGetStatus"
    ),
    route!(
        "advertising",
        "creatives",
        "GET",
        "/ads-management/v1/creatives",
        page "maxPageSize", "pageToken"
    ),
    route!(
        "analytics",
        "dimensions",
        "POST",
        "/analytics-query-api/v1/universes/{universe}/dimension-values"
    ),
    route!(
        "analytics",
        "metrics",
        "POST",
        "/analytics-query-api/v1/universes/{universe}/metrics"
    ),
    route!(
        "analytics",
        "dimension-operation",
        "GET",
        "/analytics-query-api/v1/universes/{universe}/operations/dimension-values/{operationId}",
        [path("OPERATION", "operationId")]
    ),
    route!(
        "analytics",
        "metrics-operation",
        "GET",
        "/analytics-query-api/v1/universes/{universe}/operations/metrics/{operationId}",
        [path("OPERATION", "operationId")]
    ),
    route!(
        "avatar",
        "thumbnail",
        "GET",
        "/cloud/v2/users/{user_id}:generateThumbnail",
        [path("USER", "user_id")]
    ),
    route!(
        "avatar",
        "avatar-3d",
        "GET",
        "https://thumbnails.roblox.com/v1/users/avatar-3d",
        [query("USER", "userId")]
    ),
    route!(
        "avatar",
        "outfit-3d",
        "GET",
        "https://thumbnails.roblox.com/v1/users/outfit-3d",
        [query("OUTFIT", "outfitId")]
    ),
    route!("badge", "list", "GET", "https://badges.roblox.com/v1/universes/{universe}/badges", page "limit", "cursor"),
    route!(
        "badge",
        "get",
        "GET",
        "https://badges.roblox.com/v1/badges/{badgeId}",
        [path("BADGE", "badgeId")]
    ),
    route!(
        "badge",
        "create",
        "POST",
        "/legacy-badges/v1/universes/{universe}/badges",
        multipart
    ),
    route!(
        "badge",
        "update",
        "PATCH",
        "/legacy-badges/v1/badges/{badgeId}",
        [path("BADGE", "badgeId")]
    ),
    route!(
        "badge",
        "icon",
        "POST",
        "/legacy-publish/v1/badges/{badgeId}/icon",
        [path("BADGE", "badgeId"), file("FILE", "Files")],
        multipart
    ),
    route!(
        "experiment",
        "list",
        "GET",
        "/creator-configs-public-api/v1/experimentation/universes/{universe}/experiments",
        page "maxPageSize", "skip"
    ),
    route!(
        "experiment",
        "create",
        "POST",
        "/creator-configs-public-api/v1/experimentation/universes/{universe}/experiments"
    ),
    route!(
        "experiment",
        "get",
        "GET",
        "/creator-configs-public-api/v1/experimentation/universes/{universe}/experiments/{experimentId}",
        [path("EXPERIMENT", "experimentId")]
    ),
    route!(
        "experiment",
        "update",
        "PATCH",
        "/creator-configs-public-api/v1/experimentation/universes/{universe}/experiments/{experimentId}",
        [path("EXPERIMENT", "experimentId")]
    ),
    route!(
        "experiment",
        "delete",
        "DELETE",
        "/creator-configs-public-api/v1/experimentation/universes/{universe}/experiments/{experimentId}",
        [path("EXPERIMENT", "experimentId")]
    ),
    route!(
        "experiment",
        "stats",
        "GET",
        "/creator-configs-public-api/v1/experimentation/universes/{universe}/experiments/{experimentId}/stats",
        [path("EXPERIMENT", "experimentId")]
    ),
    route!(
        "experiment",
        "complete",
        "POST",
        "/creator-configs-public-api/v1/experimentation/universes/{universe}/experiments/{experimentId}:complete",
        [path("EXPERIMENT", "experimentId")]
    ),
    route!(
        "experiment",
        "schedule",
        "POST",
        "/creator-configs-public-api/v1/experimentation/universes/{universe}/experiments/{experimentId}:schedule",
        [path("EXPERIMENT", "experimentId")]
    ),
    route!(
        "experiment",
        "start",
        "POST",
        "/creator-configs-public-api/v1/experimentation/universes/{universe}/experiments/{experimentId}:start",
        [path("EXPERIMENT", "experimentId")],
        no_body
    ),
    route!(
        "experiment",
        "calculate-mde",
        "POST",
        "/creator-configs-public-api/v1/experimentation/universes/{universe}/experiments:calculateMde"
    ),
    route!(
        "experiment",
        "operation",
        "GET",
        "/creator-configs-public-api/v1/experimentation/universes/{universe}/operations/{operationId}",
        [path("OPERATION", "operationId")]
    ),
    route!(
        "event",
        "list",
        "GET",
        "/virtual-events/v3/universes/{universe}/game-events",
        page "pageSize", "pageToken"
    ),
    route!(
        "event",
        "create",
        "POST",
        "/virtual-events/v3/universes/{universe}/game-events"
    ),
    route!(
        "event",
        "get",
        "GET",
        "/virtual-events/v3/game-events/{eventId}",
        [path("EVENT", "eventId")]
    ),
    route!(
        "event",
        "update",
        "PATCH",
        "/virtual-events/v3/game-events/{eventId}",
        [path("EVENT", "eventId")]
    ),
    route!(
        "event",
        "delete",
        "DELETE",
        "/virtual-events/v3/game-events/{eventId}",
        [path("EVENT", "eventId")]
    ),
    route!(
        "ai",
        "translate",
        "POST",
        "/cloud/v2/universes/{universe}:translateText",
        [
            body("TEXT", "text"),
            body_list("LANGUAGES", "targetLanguageCodes")
        ]
    ),
    route!(
        "ai",
        "speech",
        "POST",
        "/cloud/v2/universes/{universe}:generateSpeechAsset",
        [body("TEXT", "text")]
    ),
    route!(
        "matchmaking",
        "status",
        "GET",
        "/matchmaking-api/v1/client-status"
    ),
    route!(
        "matchmaking",
        "status-update",
        "POST",
        "/matchmaking-api/v1/client-status"
    ),
    route!(
        "matchmaking",
        "forecast",
        "POST",
        "/matchmaking-api/v1/game-instances/forecast-update"
    ),
    route!(
        "matchmaking",
        "update-status",
        "GET",
        "/matchmaking-api/v1/game-instances/get-update-status"
    ),
    route!(
        "matchmaking",
        "launch-update",
        "POST",
        "/matchmaking-api/v1/game-instances/launch-update"
    ),
    route!(
        "matchmaking",
        "shutdown",
        "POST",
        "/matchmaking-api/v1/game-instances/shutdown"
    ),
    route!(
        "matchmaking",
        "player-attribute-create",
        "POST",
        "/matchmaking-api/v1/matchmaking/player-attribute"
    ),
    route!(
        "matchmaking",
        "player-attribute-update",
        "PATCH",
        "/matchmaking-api/v1/matchmaking/player-attribute/{attributeId}",
        [path("ATTRIBUTE", "attributeId")]
    ),
    route!(
        "matchmaking",
        "player-attribute-delete",
        "DELETE",
        "/matchmaking-api/v1/matchmaking/player-attribute/{attributeId}",
        [path("ATTRIBUTE", "attributeId")]
    ),
    route!(
        "matchmaking",
        "player-attributes",
        "GET",
        "/matchmaking-api/v1/matchmaking/player-attributes/{universe}"
    ),
    route!(
        "matchmaking",
        "scoring-create",
        "POST",
        "/matchmaking-api/v1/matchmaking/scoring-configuration"
    ),
    route!(
        "matchmaking",
        "scoring-defaults",
        "GET",
        "/matchmaking-api/v1/matchmaking/scoring-configuration/default-weights"
    ),
    route!(
        "matchmaking",
        "scoring-mock",
        "GET",
        "/matchmaking-api/v1/matchmaking/scoring-configuration/generate-mock-servers"
    ),
    route!(
        "matchmaking",
        "scoring-place",
        "POST",
        "/matchmaking-api/v1/matchmaking/scoring-configuration/place"
    ),
    route!(
        "matchmaking",
        "scoring-place-delete",
        "DELETE",
        "/matchmaking-api/v1/matchmaking/scoring-configuration/place/{place}"
    ),
    route!(
        "matchmaking",
        "scoring-get",
        "GET",
        "/matchmaking-api/v1/matchmaking/scoring-configuration/{scoringConfigurationId}",
        [path("CONFIG", "scoringConfigurationId")]
    ),
    route!(
        "matchmaking",
        "scoring-update",
        "PATCH",
        "/matchmaking-api/v1/matchmaking/scoring-configuration/{scoringConfigurationId}",
        [path("CONFIG", "scoringConfigurationId")]
    ),
    route!(
        "matchmaking",
        "scoring-delete",
        "DELETE",
        "/matchmaking-api/v1/matchmaking/scoring-configuration/{scoringConfigurationId}",
        [path("CONFIG", "scoringConfigurationId")]
    ),
    route!(
        "matchmaking",
        "signal-create",
        "POST",
        "/matchmaking-api/v1/matchmaking/scoring-configuration/{scoringConfigurationId}/signals",
        [path("CONFIG", "scoringConfigurationId")]
    ),
    route!(
        "matchmaking",
        "signal-update",
        "PATCH",
        "/matchmaking-api/v1/matchmaking/scoring-configuration/{scoringConfigurationId}/signals/{signalName}",
        [
            path("CONFIG", "scoringConfigurationId"),
            path("SIGNAL", "signalName")
        ]
    ),
    route!(
        "matchmaking",
        "signal-delete",
        "DELETE",
        "/matchmaking-api/v1/matchmaking/scoring-configuration/{scoringConfigurationId}/signals/{signalName}",
        [
            path("CONFIG", "scoringConfigurationId"),
            path("SIGNAL", "signalName")
        ]
    ),
    route!(
        "matchmaking",
        "scoring-list",
        "GET",
        "/matchmaking-api/v1/matchmaking/scoring-configurations/{universe}"
    ),
    route!(
        "matchmaking",
        "scoring-places",
        "GET",
        "/matchmaking-api/v1/matchmaking/scoring-configurations/{universe}/places"
    ),
    route!(
        "matchmaking",
        "server-attribute-create",
        "POST",
        "/matchmaking-api/v1/matchmaking/server-attribute"
    ),
    route!(
        "matchmaking",
        "server-attribute-update",
        "PATCH",
        "/matchmaking-api/v1/matchmaking/server-attribute/{attributeId}",
        [path("ATTRIBUTE", "attributeId")]
    ),
    route!(
        "matchmaking",
        "server-attribute-delete",
        "DELETE",
        "/matchmaking-api/v1/matchmaking/server-attribute/{attributeId}",
        [path("ATTRIBUTE", "attributeId")]
    ),
    route!(
        "matchmaking",
        "server-attributes",
        "GET",
        "/matchmaking-api/v1/matchmaking/server-attributes/{universe}"
    ),
    route!(
        "matchmaking",
        "flags",
        "GET",
        "/matchmaking-api/v1/matchmaking/universe/{universe}/feature-flags"
    ),
    route!(
        "thumbnail",
        "personalization",
        "GET",
        "/thumbnail-personalization-api/v1/universes/{universe}/personalization",
        page "limit", "cursor"
    ),
    route!(
        "thumbnail",
        "personalization-create",
        "POST",
        "/thumbnail-personalization-api/v1/universes/{universe}/personalization/create"
    ),
    route!(
        "thumbnail",
        "personalization-update",
        "POST",
        "/thumbnail-personalization-api/v1/universes/{universe}/personalization/update"
    ),
    route!(
        "thumbnail",
        "list",
        "GET",
        "/thumbnail-personalization-api/v1/universes/{universe}/thumbnails",
        page "limit", "nextCursor"
    ),
    route!(
        "thumbnail",
        "delete",
        "DELETE",
        "/thumbnail-personalization-api/v1/universes/{universe}/thumbnails"
    ),
    route!(
        "thumbnail",
        "upload",
        "POST",
        "/thumbnail-personalization-api/v1/universes/{universe}/thumbnails/uploads",
        [file("FILE", "files")],
        multipart
    ),
    route!(
        "thumbnail",
        "upload-status",
        "GET",
        "/thumbnail-personalization-api/v1/universes/{universe}/thumbnails/uploads/status"
    ),
    route!(
        "user",
        "get",
        "GET",
        "/cloud/v2/users/{user_id}",
        [path("USER", "user_id")]
    ),
    route!(
        "user",
        "operation",
        "GET",
        "/cloud/v2/users/{user_id}/operations/{operation_id}",
        [path("USER", "user_id"), path("OPERATION", "operation_id")]
    ),
    route!(filter "inventoryItemAssetTypes=HAT,CLASSIC_PANTS;gamePasses=true", "user", "inventory", "GET", "/cloud/v2/users/{user_id}/inventory-items", [path("USER", "user_id")], page "maxPageSize", "pageToken"),
    route!(
        filter "quotaType == RateLimitUpload && assetType == Audio",
        "user",
        "asset-quotas",
        "GET",
        "/cloud/v2/users/{user_id}/asset-quotas",
        [path("USER", "user_id")],
        page "maxPageSize", "pageToken"
    ),
    route!(
        "user",
        "subscription",
        "GET",
        "/cloud/v2/universes/{universe}/subscription-products/{subscription_product_id}/subscriptions/{subscription_id}",
        [
            path("PRODUCT", "subscription_product_id"),
            path("SUBSCRIPTION", "subscription_id")
        ]
    ),
    route!(
        "group",
        "get",
        "GET",
        "/cloud/v2/groups/{group_id}",
        [path("GROUP", "group_id")]
    ),
    route!(filter "user == 'users/156'", "group", "join-requests", "GET", "/cloud/v2/groups/{group_id}/join-requests", [path("GROUP", "group_id")], page "maxPageSize", "pageToken"),
    route!(
        "group",
        "join-accept",
        "POST",
        "/cloud/v2/groups/{group_id}/join-requests/{join_request_id}:accept",
        [
            path("GROUP", "group_id"),
            path("REQUEST", "join_request_id")
        ]
    ),
    route!(
        "group",
        "join-decline",
        "POST",
        "/cloud/v2/groups/{group_id}/join-requests/{join_request_id}:decline",
        [
            path("GROUP", "group_id"),
            path("REQUEST", "join_request_id")
        ]
    ),
    route!(filter "user == 'users/156'", "group", "members", "GET", "/cloud/v2/groups/{group_id}/memberships", [path("GROUP", "group_id")], page "maxPageSize", "pageToken"),
    route!(
        "group",
        "member-update",
        "PATCH",
        "/cloud/v2/groups/{group_id}/memberships/{membership_id}",
        [
            path("GROUP", "group_id"),
            path("MEMBERSHIP", "membership_id")
        ]
    ),
    route!(
        "group",
        "role-assign",
        "POST",
        "/cloud/v2/groups/{group_id}/memberships/{membership_id}:assignRole",
        [
            path("GROUP", "group_id"),
            path("MEMBERSHIP", "membership_id"),
            body("ROLE", "role")
        ]
    ),
    route!(
        "group",
        "role-unassign",
        "POST",
        "/cloud/v2/groups/{group_id}/memberships/{membership_id}:unassignRole",
        [
            path("GROUP", "group_id"),
            path("MEMBERSHIP", "membership_id"),
            body("ROLE", "role")
        ]
    ),
    route!("group", "roles", "GET", "/cloud/v2/groups/{group_id}/roles", [path("GROUP", "group_id")], page "maxPageSize", "pageToken"),
    route!(
        "group",
        "role",
        "GET",
        "/cloud/v2/groups/{group_id}/roles/{role_id}",
        [path("GROUP", "group_id"), path("ROLE", "role_id")]
    ),
    route!(filter "archived==true", "group", "forum-categories", "GET", "/cloud/v2/groups/{group_id}/forum-categories", [path("GROUP", "group_id")], page "maxPageSize", "pageToken"),
    route!(filter "pinned==true", "group", "forum-posts", "GET", "/cloud/v2/groups/{group_id}/forum-categories/{forum_category_id}/posts", [path("GROUP", "group_id"), path("CATEGORY", "forum_category_id")], page "maxPageSize", "pageToken"),
    route!(filter "repliesToCommentId==COMMENT", "group", "forum-comments", "GET", "/cloud/v2/groups/{group_id}/forum-categories/{forum_category_id}/posts/{post_id}/comments", [path("GROUP", "group_id"), path("CATEGORY", "forum_category_id"), path("POST", "post_id")], page "maxPageSize", "pageToken"),
    route!(
        "group",
        "can-manage",
        "GET",
        "/legacy-develop/v1/user/groups/canmanage"
    ),
    route!(
        "group",
        "policies",
        "POST",
        "/legacy-groups/v1/groups/policies"
    ),
    route!("group", "audit", "GET", "/legacy-groups/v1/groups/{group_id}/audit-log", [path("GROUP", "group_id")], page "limit", "cursor"),
    route!(
        "group",
        "description",
        "PATCH",
        "/legacy-groups/v1/groups/{group_id}/description",
        [
            path("GROUP", "group_id"),
            body("DESCRIPTION", "description")
        ]
    ),
    route!(
        "group",
        "notification-preference",
        "PATCH",
        "/legacy-groups/v1/groups/{group_id}/notification-preference",
        [path("GROUP", "group_id")]
    ),
    route!(
        "group",
        "settings",
        "GET",
        "/legacy-groups/v1/groups/{group_id}/settings",
        [path("GROUP", "group_id")]
    ),
    route!(
        "group",
        "settings-update",
        "PATCH",
        "/legacy-groups/v1/groups/{group_id}/settings",
        [path("GROUP", "group_id")]
    ),
    route!(
        "group",
        "pending",
        "GET",
        "/legacy-groups/v1/user/groups/pending"
    ),
    route!(
        "interaction",
        "following",
        "GET",
        "/legacy-followings/v2/users/{user_id}/universes",
        [path("USER", "user_id")]
    ),
    route!(
        "interaction",
        "following-v1",
        "GET",
        "/legacy-followings/v1/users/{user_id}/universes",
        [path("USER", "user_id")]
    ),
    route!(
        "interaction",
        "follow",
        "POST",
        "/legacy-followings/v1/users/{user_id}/universes/{universe_id}",
        [path("USER", "user_id"), path("UNIVERSE", "universe_id")]
    ),
    route!(
        "interaction",
        "unfollow",
        "DELETE",
        "/legacy-followings/v1/users/{user_id}/universes/{universe_id}",
        [path("USER", "user_id"), path("UNIVERSE", "universe_id")]
    ),
    route!(
        "interaction",
        "status",
        "GET",
        "/legacy-followings/v1/users/{user_id}/universes/{universe_id}/status",
        [path("USER", "user_id"), path("UNIVERSE", "universe_id")]
    ),
    route!(
        "team",
        "list",
        "GET",
        "/legacy-develop/v1/universes/multiget/teamcreate",
        [query("UNIVERSES", "ids")]
    ),
    route!(
        "team",
        "get",
        "GET",
        "/legacy-develop/v1/universes/{universe}/teamcreate"
    ),
    route!(
        "team",
        "update",
        "PATCH",
        "/legacy-develop/v1/universes/{universe}/teamcreate"
    ),
    route!(
        "team",
        "remove-members",
        "DELETE",
        "/legacy-develop/v1/universes/{universe}/teamcreate/memberships"
    ),
    route!("team", "members", "GET", "/legacy-develop/v1/places/{place}/teamcreate/active_session/members", page "limit", "cursor"),
    route!(
        "team",
        "stop-test",
        "DELETE",
        "/legacy-develop/v2/teamtest/{place}"
    ),
    route!(
        "localization",
        "badge-description",
        "PATCH",
        "/legacy-game-internationalization/v1/badges/{badge_id}/description/language-codes/{language}",
        [
            path("BADGE", "badge_id"),
            path("LANGUAGE", "language"),
            body("DESCRIPTION", "description")
        ]
    ),
    route!(
        "localization",
        "badge-icons",
        "GET",
        "/legacy-game-internationalization/v1/badges/{badge_id}/icons",
        [path("BADGE", "badge_id")]
    ),
    route!(
        "localization",
        "badge-icon-set",
        "POST",
        "/legacy-game-internationalization/v1/badges/{badge_id}/icons/language-codes/{language}",
        [
            path("BADGE", "badge_id"),
            path("LANGUAGE", "language"),
            file("FILE", "Files")
        ],
        multipart
    ),
    route!(
        "localization",
        "badge-icon-delete",
        "DELETE",
        "/legacy-game-internationalization/v1/badges/{badge_id}/icons/language-codes/{language}",
        [path("BADGE", "badge_id"), path("LANGUAGE", "language")]
    ),
    route!(
        "localization",
        "badge-info",
        "GET",
        "/legacy-game-internationalization/v1/badges/{badge_id}/name-description",
        [path("BADGE", "badge_id")]
    ),
    route!(
        "localization",
        "badge-info-set",
        "PATCH",
        "/legacy-game-internationalization/v1/badges/{badge_id}/name-description/language-codes/{language}",
        [
            path("BADGE", "badge_id"),
            path("LANGUAGE", "language"),
            body("NAME", "name"),
            body("DESCRIPTION", "description")
        ]
    ),
    route!(
        "localization",
        "badge-info-delete",
        "DELETE",
        "/legacy-game-internationalization/v1/badges/{badge_id}/name-description/language-codes/{language}",
        [path("BADGE", "badge_id"), path("LANGUAGE", "language")]
    ),
    route!(
        "localization",
        "badge-name",
        "PATCH",
        "/legacy-game-internationalization/v1/badges/{badge_id}/name/language-codes/{language}",
        [
            path("BADGE", "badge_id"),
            path("LANGUAGE", "language"),
            body("NAME", "name")
        ]
    ),
    route!(
        "localization",
        "product-description",
        "PATCH",
        "/legacy-game-internationalization/v1/developer-products/{product_id}/description/language-codes/{language}",
        [
            path("PRODUCT", "product_id"),
            path("LANGUAGE", "language"),
            body("DESCRIPTION", "description")
        ]
    ),
    route!(
        "localization",
        "product-icons",
        "GET",
        "/legacy-game-internationalization/v1/developer-products/{product_id}/icons",
        [path("PRODUCT", "product_id")]
    ),
    route!(
        "localization",
        "product-icon-set",
        "POST",
        "/legacy-game-internationalization/v1/developer-products/{product_id}/icons/language-codes/{language}",
        [
            path("PRODUCT", "product_id"),
            path("LANGUAGE", "language"),
            file("FILE", "Files")
        ],
        multipart
    ),
    route!(
        "localization",
        "product-icon-delete",
        "DELETE",
        "/legacy-game-internationalization/v1/developer-products/{product_id}/icons/language-codes/{language}",
        [path("PRODUCT", "product_id"), path("LANGUAGE", "language")]
    ),
    route!(
        "localization",
        "product-info",
        "GET",
        "/legacy-game-internationalization/v1/developer-products/{product_id}/name-description",
        [path("PRODUCT", "product_id")]
    ),
    route!(
        "localization",
        "product-info-set",
        "PATCH",
        "/legacy-game-internationalization/v1/developer-products/{product_id}/name-description/language-codes/{language}",
        [
            path("PRODUCT", "product_id"),
            path("LANGUAGE", "language"),
            body("NAME", "name"),
            body("DESCRIPTION", "description")
        ]
    ),
    route!(
        "localization",
        "product-info-delete",
        "DELETE",
        "/legacy-game-internationalization/v1/developer-products/{product_id}/name-description/language-codes/{language}",
        [path("PRODUCT", "product_id"), path("LANGUAGE", "language")]
    ),
    route!(
        "localization",
        "product-name",
        "PATCH",
        "/legacy-game-internationalization/v1/developer-products/{product_id}/name/language-codes/{language}",
        [
            path("PRODUCT", "product_id"),
            path("LANGUAGE", "language"),
            body("NAME", "name")
        ]
    ),
    route!(
        "localization",
        "pass-description",
        "PATCH",
        "/legacy-game-internationalization/v1/game-passes/{pass_id}/description/language-codes/{language}",
        [
            path("PASS", "pass_id"),
            path("LANGUAGE", "language"),
            body("DESCRIPTION", "description")
        ]
    ),
    route!(
        "localization",
        "pass-icons",
        "GET",
        "/legacy-game-internationalization/v1/game-passes/{pass_id}/icons",
        [path("PASS", "pass_id")]
    ),
    route!(
        "localization",
        "pass-icon-set",
        "POST",
        "/legacy-game-internationalization/v1/game-passes/{pass_id}/icons/language-codes/{language}",
        [
            path("PASS", "pass_id"),
            path("LANGUAGE", "language"),
            file("FILE", "Files")
        ],
        multipart
    ),
    route!(
        "localization",
        "pass-icon-delete",
        "DELETE",
        "/legacy-game-internationalization/v1/game-passes/{pass_id}/icons/language-codes/{language}",
        [path("PASS", "pass_id"), path("LANGUAGE", "language")]
    ),
    route!(
        "localization",
        "pass-info",
        "GET",
        "/legacy-game-internationalization/v1/game-passes/{pass_id}/name-description",
        [path("PASS", "pass_id")]
    ),
    route!(
        "localization",
        "pass-info-set",
        "PATCH",
        "/legacy-game-internationalization/v1/game-passes/{pass_id}/name-description/language-codes/{language}",
        [
            path("PASS", "pass_id"),
            path("LANGUAGE", "language"),
            body("NAME", "name"),
            body("DESCRIPTION", "description")
        ]
    ),
    route!(
        "localization",
        "pass-info-delete",
        "DELETE",
        "/legacy-game-internationalization/v1/game-passes/{pass_id}/name-description/language-codes/{language}",
        [path("PASS", "pass_id"), path("LANGUAGE", "language")]
    ),
    route!(
        "localization",
        "pass-name",
        "PATCH",
        "/legacy-game-internationalization/v1/game-passes/{pass_id}/name/language-codes/{language}",
        [
            path("PASS", "pass_id"),
            path("LANGUAGE", "language"),
            body("NAME", "name")
        ]
    ),
    route!(
        "localization",
        "game-icon",
        "GET",
        "/legacy-game-internationalization/v1/game-icon/games/{universe}"
    ),
    route!(
        "localization",
        "game-icon-set",
        "POST",
        "/legacy-game-internationalization/v1/game-icon/games/{universe}/language-codes/{language}",
        [path("LANGUAGE", "language"), file("FILE", "Files")],
        multipart
    ),
    route!(
        "localization",
        "game-icon-delete",
        "DELETE",
        "/legacy-game-internationalization/v1/game-icon/games/{universe}/language-codes/{language}",
        [path("LANGUAGE", "language")]
    ),
    route!(
        "localization",
        "thumbnail-alt",
        "POST",
        "/legacy-game-internationalization/v1/game-thumbnails/games/{universe}/language-codes/{language}/alt-text",
        [
            path("LANGUAGE", "language"),
            typed("THUMBNAIL", "thumbnailId"),
            body("TEXT", "altText")
        ]
    ),
    route!(
        "localization",
        "thumbnail-image",
        "POST",
        "/legacy-game-internationalization/v1/game-thumbnails/games/{universe}/language-codes/{language}/image",
        [path("LANGUAGE", "language"), file("FILE", "Files")],
        multipart
    ),
    route!(
        "localization",
        "thumbnail-order",
        "POST",
        "/legacy-game-internationalization/v1/game-thumbnails/games/{universe}/language-codes/{language}/images/order",
        [path("LANGUAGE", "language")]
    ),
    route!(
        "localization",
        "thumbnail-delete",
        "DELETE",
        "/legacy-game-internationalization/v1/game-thumbnails/games/{universe}/language-codes/{language}/images/{image_id}",
        [path("LANGUAGE", "language"), path("IMAGE", "image_id")]
    ),
    route!(
        "localization",
        "game-history",
        "POST",
        "/legacy-game-internationalization/v1/name-description/games/translation-history"
    ),
    route!(
        "localization",
        "game-info",
        "PATCH",
        "/legacy-game-internationalization/v1/name-description/games/{universe}"
    ),
    route!(
        "localization",
        "source-language",
        "PATCH",
        "/legacy-game-internationalization/v1/source-language/games/{universe}",
        [query("LANGUAGE", "languageCode")]
    ),
    route!(
        "localization",
        "languages",
        "PATCH",
        "/legacy-game-internationalization/v1/supported-languages/games/{universe}",
        [root_body("LANGUAGES")]
    ),
    route!(
        "localization",
        "automatic-status",
        "GET",
        "/legacy-game-internationalization/v1/supported-languages/games/{universe}/automatic-translation-status"
    ),
    route!(
        "localization",
        "automatic-set",
        "PATCH",
        "/legacy-game-internationalization/v1/supported-languages/games/{universe}/languages/{language}/automatic-translation-status",
        [path("LANGUAGE", "language"), root_body("ENABLED")]
    ),
    route!(
        "localization",
        "image-translation-set",
        "PATCH",
        "/legacy-game-internationalization/v1/supported-languages/games/{universe}/languages/{language}/image-translation-status",
        [path("LANGUAGE", "language"), root_body("ENABLED")]
    ),
    route!(
        "localization",
        "display-translation-set",
        "PATCH",
        "/legacy-game-internationalization/v1/supported-languages/games/{universe}/languages/{language}/universe-display-info-automatic-translation-settings",
        [path("LANGUAGE", "language"), root_body("ENABLED")]
    ),
    route!(
        "localization",
        "display-translation",
        "GET",
        "/legacy-game-internationalization/v1/supported-languages/games/{universe}/universe-display-info-automatic-translation-settings"
    ),
    route!(
        "localization",
        "auto-table",
        "POST",
        "/legacy-localization-tables/v1/autolocalization/games/{universe}/autolocalizationtable"
    ),
    route!(
        "localization",
        "auto-settings",
        "PATCH",
        "/legacy-localization-tables/v1/autolocalization/games/{universe}/settings"
    ),
    route!(
        "localization",
        "metadata",
        "GET",
        "/legacy-localization-tables/v1/autolocalization/metadata"
    ),
    route!(
        "localization",
        "limits",
        "GET",
        "/legacy-localization-tables/v1/localization-table/limits"
    ),
    route!(
        "localization",
        "table",
        "GET",
        "/legacy-localization-tables/v1/localization-table/tables/{table_id}",
        [path("TABLE", "table_id")]
    ),
    route!(
        "localization",
        "table-update",
        "PATCH",
        "/legacy-localization-tables/v1/localization-table/tables/{table_id}",
        [path("TABLE", "table_id")]
    ),
    route!("localization", "entries", "GET", "/legacy-localization-tables/v1/localization-table/tables/{table_id}/entries", [path("TABLE", "table_id")], cursor "cursor"),
    route!(
        "localization",
        "entry-history",
        "POST",
        "/legacy-localization-tables/v1/localization-table/tables/{table_id}/entries/translation-history",
        [path("TABLE", "table_id")]
    ),
    route!(
        "localization",
        "entry-count",
        "GET",
        "/legacy-localization-tables/v1/localization-table/tables/{table_id}/entry-count",
        [path("TABLE", "table_id")]
    ),
    route!(
        "asset",
        "deliver",
        "GET",
        "/asset-delivery-api/v1/assetId/{assetId}",
        [path("ASSET", "assetId")]
    ),
    route!(
        "asset",
        "deliver-version",
        "GET",
        "/asset-delivery-api/v1/assetId/{assetId}/version/{versionNumber}",
        [path("ASSET", "assetId"), path("VERSION", "versionNumber")]
    ),
    route!(
        "asset",
        "permissions",
        "PATCH",
        "/asset-permissions-api/v1/assets/permissions",
        [],
        json "application/json-patch+json"
    ),
    route!(
        "asset",
        "create",
        "POST",
        "/assets/v1/assets",
        [
            body("TYPE", "assetType"),
            body("NAME", "displayName"),
            body("DESCRIPTION", "description"),
            file("FILE", "fileContent")
        ],
        multipart "request"
    ),
    route!(
        "asset",
        "get",
        "GET",
        "/assets/v1/assets/{assetId}",
        [path("ASSET", "assetId")]
    ),
    route!(
        "asset",
        "update",
        "PATCH",
        "/assets/v1/assets/{assetId}",
        [path_body("ASSET", "assetId", "assetId", "")],
        multipart "request"
    ),
    route!(pages 50, filter "published == true", "asset", "versions", "GET", "/assets/v1/assets/{assetId}/versions", [path("ASSET", "assetId")], page "maxPageSize", "pageToken"),
    route!(
        "asset",
        "version",
        "GET",
        "/assets/v1/assets/{assetId}/versions/{versionNumber}",
        [path("ASSET", "assetId"), path("VERSION", "versionNumber")]
    ),
    route!(
        "asset",
        "rollback",
        "POST",
        "/assets/v1/assets/{assetId}/versions:rollback",
        [
            path("ASSET", "assetId"),
            asset_version_form("VERSION", "assetId", "assetVersion")
        ],
        multipart
    ),
    route!(
        "asset",
        "archive",
        "POST",
        "/assets/v1/assets/{assetId}:archive",
        [path("ASSET", "assetId")]
    ),
    route!(
        "asset",
        "restore",
        "POST",
        "/assets/v1/assets/{assetId}:restore",
        [path("ASSET", "assetId")]
    ),
    route!(
        "asset",
        "operation",
        "GET",
        "/assets/v1/operations/{operationId}",
        [path("OPERATION", "operationId")]
    ),
    route!(
        "asset",
        "search",
        "GET",
        "/toolbox-service/v2/assets:search",
        page "maxPageSize", "pageToken"
    ),
    route!(
        "asset",
        "toolbox-get",
        "GET",
        "/toolbox-service/v2/assets/{id}",
        [path("ASSET", "id")]
    ),
    route!(
        "asset",
        "thumbnail-3d",
        "GET",
        "https://thumbnails.roblox.com/v1/assets-thumbnail-3d",
        [query("ASSET", "assetId")]
    ),
    route!(
        "creator-store",
        "get",
        "GET",
        "/cloud/v2/creator-store-products/{creator_store_product_id}",
        [path("PRODUCT", "creator_store_product_id")]
    ),
    route!(
        "creator-store",
        "create",
        "POST",
        "/cloud/v2/creator-store-products"
    ),
    route!(
        "creator-store",
        "update",
        "PATCH",
        "/cloud/v2/creator-store-products/{creator_store_product_id}",
        [path("PRODUCT", "creator_store_product_id")]
    ),
    route!("creator-store", "saves", "GET", "/toolbox-service/v1/saves", limit "limit"),
    route!(
        "creator-store",
        "save-create",
        "POST",
        "/toolbox-service/v1/saves"
    ),
    route!(
        "creator-store",
        "save-delete",
        "DELETE",
        "/toolbox-service/v1/saves"
    ),
    route!(
        "creator-store",
        "save-delete-batch",
        "POST",
        "/toolbox-service/v1/saves:bulkDelete"
    ),
    route!(
        "creator-store",
        "search",
        "POST",
        "/toolbox-service/v2/assets:search"
    ),
    route!("pass", "list", "GET", "/game-passes/v1/universes/{universe}/game-passes/creator", page "pageSize", "pageToken"),
    route!(
        "pass",
        "get",
        "GET",
        "/game-passes/v1/universes/{universe}/game-passes/{gamePassId}/creator",
        [path("PASS", "gamePassId")]
    ),
    route!(
        "pass",
        "create",
        "POST",
        "/game-passes/v1/universes/{universe}/game-passes",
        [form("NAME", "name")],
        multipart
    ),
    route!(
        "pass",
        "update",
        "PATCH",
        "/game-passes/v1/universes/{universe}/game-passes/{gamePassId}",
        [path("PASS", "gamePassId")],
        multipart
    ),
    route!("product", "list", "GET", "/developer-products/v2/universes/{universe}/developer-products/creator", page "pageSize", "pageToken"),
    route!(
        "product",
        "get",
        "GET",
        "/developer-products/v2/universes/{universe}/developer-products/{productId}/creator",
        [path("PRODUCT", "productId")]
    ),
    route!(
        "product",
        "create",
        "POST",
        "/developer-products/v2/universes/{universe}/developer-products",
        [form("NAME", "name")],
        multipart
    ),
    route!(
        "product",
        "update",
        "PATCH",
        "/developer-products/v2/universes/{universe}/developer-products/{productId}",
        [path("PRODUCT", "productId")],
        multipart
    ),
    route!(
        "config",
        "get",
        "GET",
        "/creator-configs-public-api/v1/configs/universes/{universe}/repositories/{repository}",
        [path("REPOSITORY", "repository")]
    ),
    route!(
        "config",
        "full",
        "GET",
        "/creator-configs-public-api/v1/configs/universes/{universe}/repositories/{repository}/full",
        [path("REPOSITORY", "repository")]
    ),
    route!(
        "config",
        "draft",
        "GET",
        "/creator-configs-public-api/v1/configs/universes/{universe}/repositories/{repository}/draft",
        [path("REPOSITORY", "repository")]
    ),
    route!(
        "config",
        "draft-update",
        "PATCH",
        "/creator-configs-public-api/v1/configs/universes/{universe}/repositories/{repository}/draft",
        [path("REPOSITORY", "repository")]
    ),
    route!(
        "config",
        "draft-overwrite",
        "PUT",
        "/creator-configs-public-api/v1/configs/universes/{universe}/repositories/{repository}/draft:overwrite",
        [path("REPOSITORY", "repository")]
    ),
    route!(
        "config",
        "draft-delete",
        "DELETE",
        "/creator-configs-public-api/v1/configs/universes/{universe}/repositories/{repository}/draft",
        [path("REPOSITORY", "repository")]
    ),
    route!(
        "config",
        "publish",
        "POST",
        "/creator-configs-public-api/v1/configs/universes/{universe}/repositories/{repository}/publish",
        [path("REPOSITORY", "repository")]
    ),
    route!("config", "revisions", "GET", "/creator-configs-public-api/v1/configs/universes/{universe}/repositories/{repository}/revisions", [path("REPOSITORY", "repository")], page "MaxPageSize", "Skip"),
    route!(
        "config",
        "restore",
        "POST",
        "/creator-configs-public-api/v1/configs/universes/{universe}/repositories/{repository}/revisions/{revisionId}/restore",
        [
            path("REPOSITORY", "repository"),
            path("REVISION", "revisionId")
        ]
    ),
    route!(
        "luau",
        "input",
        "POST",
        "/cloud/v2/universes/{universe}/luau-execution-session-task-binary-inputs"
    ),
    route!(
        "luau",
        "run",
        "POST",
        "/cloud/v2/universes/{universe}/places/{place}/luau-execution-session-tasks",
        [body("[LUAU]", "script")]
    ),
    route!(
        "luau",
        "run-version",
        "POST",
        "/cloud/v2/universes/{universe}/places/{place}/versions/{version_id}/luau-execution-session-tasks",
        [path("VERSION", "version_id"), body("[LUAU]", "script")]
    ),
    route!(
        "luau",
        "task",
        "GET",
        "/cloud/v2/universes/{universe}/places/{place}/versions/{version_id}/luau-execution-sessions/{session_id}/tasks/{task_id}",
        [
            path("VERSION", "version_id"),
            path("SESSION", "session_id"),
            path("TASK", "task_id")
        ]
    ),
    route!("luau", "logs", "GET", "/cloud/v2/universes/{universe}/places/{place}/versions/{version_id}/luau-execution-sessions/{session_id}/tasks/{task_id}/logs", [path("VERSION", "version_id"), path("SESSION", "session_id"), path("TASK", "task_id")], page "maxPageSize", "pageToken"),
    route!(
        "server",
        "restarts",
        "GET",
        "/server-management/v1/universes/{universe}/restarts"
    ),
    route!(
        "server",
        "restart",
        "POST",
        "/server-management/v1/universes/{universe}/restarts"
    ),
    route!(
        "server",
        "forecast",
        "GET",
        "/server-management/v1/universes/{universe}/restarts:forecast"
    ),
    route!(
        "server",
        "filter-options",
        "GET",
        "/server-management/v1/universes/{universe}/places/{place}/game-servers:filter-options"
    ),
    route!(filter r#"occupancy >= 3 && serverRegion == "FRA""#, "server", "list", "GET", "/server-management/v1/universes/{universe}/places/{place}/versions/{version}/game-servers", [path("[VERSION]", "version")], page "MaxPageSize", "PageToken"),
    route!(filter r#"search == "DataStore" && severity == 3"#, "server", "logs", "GET", "/server-management/v1/universes/{universe}/places/{place}/versions/{version}/game-servers/{job}/logs", [path("VERSION", "version"), path("JOB", "job")], page "MaxPageSize", "PageToken"),
];

const METRIC_SHAPES: &[&str] = &["--compact", "--nonzero", "--summary", "--group-by day|hour"];

/// What Renium adds to an action, or does in several requests: the category,
/// the usage, what it is and the options it has besides those of its request.
static COMPOSITES: &[(&str, &str, &str, &[&str])] = &[
    (
        "server",
        "logs [VERSION] [JOB...]",
        "group duplicate logs across up to 128 jobs, --active for active jobs only; without VERSION those of the servers that run now",
        &["--grep TEXT", "--severity LEVEL", "--active"],
    ),
    (
        "universe",
        "migrate PLACE_ID...",
        "--preview for the forecast, --wait for a bounded watch after restarting outdated servers",
        &[
            "--preview",
            "--wait",
            "--wait-timeout SECONDS",
            "--output PATH",
        ],
    ),
    (
        "data",
        "get STORE KEY...",
        "use key{00..15}, --select FIELD, --sum FIELD and --group-by 1,2",
        &[
            "--select FIELD",
            "--sum FIELD",
            "--group-by POSITION",
            "--raw",
        ],
    ),
    (
        "analytics",
        "metrics",
        "--wait for the values, --compact, --nonzero, --summary and --group-by day to shape them",
        METRIC_SHAPES,
    ),
    (
        "analytics",
        "metrics-operation OPERATION",
        "the same options for the values of a query that ran on",
        METRIC_SHAPES,
    ),
    (
        "server",
        "list [VERSION]",
        "without VERSION the running servers and players of every version, by version",
        &["--active"],
    ),
    (
        "server",
        "find JOB",
        "the server with this job ID and its version, running or ended",
        &["--active", "--output PATH"],
    ),
    (
        "product",
        "create NAME",
        "--price, --description, --image, --for-sale, --regional-pricing and --managed-pricing set its fields",
        &[
            "--description TEXT",
            "--price ROBUX",
            "--image PATH",
            "--for-sale",
            "--regional-pricing",
            "--managed-pricing",
        ],
    ),
    (
        "product",
        "update PRODUCT",
        "the same options, --name and --store-page change its fields",
        &[
            "--name NAME",
            "--description TEXT",
            "--price ROBUX",
            "--image PATH",
            "--for-sale",
            "--regional-pricing",
            "--managed-pricing",
            "--store-page",
        ],
    ),
];

static ALIASES: &[(&str, &str, &str)] = &[
    ("universe", "restart-servers", "restart"),
    ("server", "restart-servers", "restart"),
    ("data", "list", "stores"),
    ("data", "keys", "entries"),
    ("place", "versions", "history"),
];

const UNIVERSE_NAMES: &[&str] = &[
    "universe",
    "universe_id",
    "universeId",
    "game",
    "game_id",
    "gameId",
];
const PLACE_NAMES: &[&str] = &["place", "place_id", "placeId"];
const DESTRUCTIVE_WORDS: &[&str] = &[
    "restart",
    "shutdown",
    "flush",
    "delete",
    "remove",
    "deactivate",
    "archive",
    "discard",
    "rollback",
];

impl Route {
    fn paged(&self) -> bool {
        self.cursor.is_some()
    }

    /// Whether the answer can be an operation that is still running.
    fn runs_on(&self) -> bool {
        self.action.ends_with("operation")
            || self.action.starts_with("instance-")
            || matches!(
                (self.category, self.action),
                ("analytics", "dimensions" | "metrics")
                    | ("asset", "create" | "update")
                    | ("avatar", "thumbnail")
                    | ("ai", "speech")
                    | ("memory", "flush")
                    | ("luau", "run" | "run-version" | "task")
            )
    }

    /// The options that mean something to this operation.
    fn options(&self) -> Vec<&'static str> {
        let writes = self.method != "GET";
        let json = matches!(
            self.body_mode,
            BodyMode::Json(_) | BodyMode::Multipart(Some(_))
        );
        let multipart = matches!(self.body_mode, BodyMode::Multipart(_));
        let sends = !matches!(self.body_mode, BodyMode::None);
        [
            (self.paged() || self.limit.is_some(), "--limit N"),
            (self.paged(), "--all"),
            (self.paged(), "--pages N"),
            (self.paged(), "--cursor TOKEN"),
            (self.filter.is_some(), "--filter EXPRESSION"),
            (self.path.contains("{scope_id}"), "--scope NAME"),
            (writes && json, "--field NAME=VALUE"),
            (writes && multipart, "--form NAME=VALUE"),
            (writes && multipart, "--file NAME=PATH"),
            (writes && sends, "--content-type MIME"),
            (writes, "--if-match ETAG"),
            (self.runs_on(), "--wait"),
            (self.runs_on(), "--wait-timeout SECONDS"),
            (true, "--query NAME=VALUE"),
            (true, "--output PATH"),
        ]
        .into_iter()
        .filter_map(|(has, option)| has.then_some(option))
        .collect()
    }

    fn destructive(&self) -> bool {
        self.method == "DELETE"
            || (self.method != "GET"
                && self
                    .action
                    .split('-')
                    .any(|word| DESTRUCTIVE_WORDS.contains(&word)))
    }

    fn usage(&self) -> String {
        std::iter::once(self.action)
            .chain(self.operands.iter().map(|operand| operand.label))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// A resolved request context whose credentials are read on the first send
/// and reused by every request after it.
pub(super) struct Access<'a> {
    pub(super) identity: CloudIdentity,
    key_env: &'a str,
    oauth_env: Option<&'a str>,
    anonymous: bool,
    auth: OnceLock<CloudAuth>,
}

impl<'a> Access<'a> {
    pub(super) fn new(
        identity: CloudIdentity,
        key_env: &'a str,
        oauth_env: Option<&'a str>,
        anonymous: bool,
    ) -> Self {
        Self {
            identity,
            key_env,
            oauth_env,
            anonymous,
            auth: OnceLock::new(),
        }
    }

    pub(super) fn send(&self, request: Value) -> Result<Value> {
        if request["path"].as_str().is_some_and(is_public) {
            return execute_authorized(self.identity, &CloudAuth::Anonymous, request)
                .map_err(cloud_error);
        }
        let auth = match self.auth.get() {
            Some(auth) => auth,
            None => {
                let auth =
                    CloudAuth::from_env(self.anonymous, self.key_env, self.oauth_env, "cloud")
                        .map_err(cloud_error)?;
                self.auth.get_or_init(|| auth)
            }
        };
        execute_authorized(self.identity, auth, request).map_err(cloud_error)
    }
}

fn kebab(name: &str) -> String {
    let mut result = String::with_capacity(name.len() + 4);
    let mut after_word = false;
    for character in name.trim().chars() {
        if matches!(character, '_' | ' ') {
            result.push('-');
            after_word = false;
            continue;
        }
        if character.is_ascii_uppercase() && after_word {
            result.push('-');
        }
        after_word = character.is_ascii_lowercase() || character.is_ascii_digit();
        result.push(character.to_ascii_lowercase());
    }
    result
}

fn category_actions(category: &str) -> impl Iterator<Item = &'static str> + '_ {
    ROUTES
        .iter()
        .filter(move |route| route.category == category)
        .map(|route| route.action)
        .chain(
            COMPOSITES
                .iter()
                .filter(move |composite| composite.0 == category)
                .filter_map(|composite| composite.1.split_whitespace().next()),
        )
}

/// The action a name stands for in a category.
fn named(category: &str, name: &str) -> Option<&'static str> {
    let name = kebab(name);
    let alias = ALIASES
        .iter()
        .find(|(of, alias, _)| *of == category && *alias == name);
    let name = match (alias, name.as_str()) {
        (Some((_, _, target)), _) => target,
        (None, "show") => "get",
        (None, name) => name,
    };
    category_actions(category).find(|candidate| *candidate == name)
}

/// What a category does without an action: the read that needs no values.
fn default_action(category: &str) -> Option<&'static str> {
    ["get", "list"].into_iter().find_map(|name| {
        let action = named(category, name)?;
        let route = find_route(category, action).ok()?;
        let needs = |operand: &Operand| !operand.optional();
        (!route.operands.iter().any(needs)).then_some(action)
    })
}

/// How an operation is written and the options it takes, for an action as it
/// was typed.
pub(super) fn operation(category: &str, action: &str) -> Option<(String, Vec<&'static str>)> {
    let action = named(category, action)?;
    let route = find_route(category, action).ok();
    let composite = COMPOSITES
        .iter()
        .find(|row| row.0 == category && row.1.split_whitespace().next() == Some(action));
    let usage = match (route, composite) {
        (Some(route), None) => route.usage(),
        (_, composite) => composite?.1.to_string(),
    };
    let mut options = composite.map_or(&[][..], |row| row.3).to_vec();
    options.extend(route.into_iter().flat_map(Route::options));
    Some((format!("rbx oc {category} {usage}"), options))
}

/// Refuses an option the operation has no use for, which would otherwise pass
/// for one that was followed.
pub(super) fn check_options(
    category: &str,
    action: &str,
    args: &RouteArgs,
    more: &[(&str, bool)],
) -> Result<()> {
    let shape = &args.analysis;
    let given = [
        ("--limit", args.limit.is_some()),
        ("--all", args.all),
        ("--pages", args.pages.is_some()),
        ("--cursor", args.cursor.is_some()),
        ("--filter", args.filter.is_some()),
        ("--scope", args.scope.is_some()),
        ("--field", !args.field.is_empty()),
        ("--form", !args.form.is_empty()),
        ("--file", !args.file.is_empty()),
        ("--content-type", args.content_type.is_some()),
        ("--if-match", args.if_match.is_some()),
        ("--wait", args.wait),
        ("--query", !args.query.is_empty()),
        ("--output", args.output.is_some()),
        ("--select", !shape.select.is_empty()),
        ("--sum", !shape.sum.is_empty()),
        ("--group-by", !shape.group_by.is_empty()),
        ("--raw", shape.raw),
        ("--compact", shape.compact),
        ("--nonzero", shape.nonzero),
        ("--summary", shape.summary),
        ("--preview", shape.preview),
    ];
    let (usage, options) = operation(category, action).context("Unknown Open Cloud operation")?;
    let has = |name: &str| {
        options
            .iter()
            .any(|option| option.split(' ').next() == Some(name))
    };
    let mut given = given.iter().chain(more).filter(|(_, given)| *given);
    match given.find(|(name, _)| !has(name)) {
        Some((name, _)) => bail!("{}", no_option(&usage, name, &options)),
        None => Ok(()),
    }
}

pub(super) fn no_option(usage: &str, name: &str, options: &[&str]) -> String {
    format!("`{usage}` has no {name}; it takes {}", options.join(", "))
}

/// The canonical action for what was typed, or the category's own when none
/// was.
pub(super) fn resolve_action(category: &str, action: Option<&str>) -> Result<&'static str> {
    if category_actions(category).next().is_none() {
        bail!("Unknown Open Cloud category '{category}'");
    }
    match action {
        Some(action) => {
            named(category, action).with_context(|| available_error(category, action))
        }
        None => default_action(category).with_context(|| {
            format!(
                "rbx oc {category} needs an ACTION: {}; `rbx oc {category} --help` shows each with its method and path",
                category_actions(category).collect::<Vec<_>>().join(", ")
            )
        }),
    }
}

fn find_route(category: &str, action: &str) -> Result<&'static Route> {
    ROUTES
        .iter()
        .find(|route| route.category == category && route.action == action)
        .with_context(|| format!("rbx oc {category} {action} is not a single request"))
}

/// Read-only API calls that leave no file behind.
pub(super) fn reads_only(category: &str, args: &RouteArgs) -> bool {
    args.output.is_none()
        && (category == "universe"
            && args.action.as_deref() == Some("migrate")
            && args.analysis.preview
            || resolve_action(category, args.action.as_deref())
                .and_then(|action| find_route(category, action))
                .is_ok_and(|route| {
                    route.method == "GET" && route.action != "queue-read"
                        || (category == "analytics" && route.action == "metrics")
                }))
}

/// The help text listing a category's actions, one line each, read from the
/// route table.
pub(super) fn category_help(category: &str) -> String {
    use std::fmt::Write as _;

    let routes = ROUTES
        .iter()
        .filter(|route| route.category == category)
        .collect::<Vec<_>>();
    let mut rows = routes
        .iter()
        .map(|route| {
            let mut description = format!("{:<6} {}", route.method, route.path);
            if route.paged() {
                description.push_str("  (paged)");
            }
            if route.destructive() {
                description.push_str("  (destructive)");
            }
            if let Some(example) = route.filter {
                let _ = write!(description, "  ({})", filter_option(example));
            }
            (route.usage(), description)
        })
        .collect::<Vec<_>>();
    for (_, usage, summary, _) in COMPOSITES.iter().filter(|row| row.0 == category) {
        let action = usage.split_whitespace().next().unwrap_or(usage);
        let at = rows
            .iter()
            .rposition(|(row, _)| row.split_whitespace().next() == Some(action))
            .map_or(rows.len(), |index| index + 1);
        rows.insert(at, ((*usage).to_string(), (*summary).to_string()));
    }
    let width = rows.iter().map(|(usage, _)| usage.len()).max().unwrap_or(0);
    let mut text = String::from("Actions:\n");
    for (usage, description) in rows {
        let _ = writeln!(text, "  {usage:<width$}  {description}");
    }
    let mut sources = Vec::new();
    let uses = |names: &[&str]| {
        routes
            .iter()
            .any(|route| placeholders(route.path).any(|placeholder| names.contains(&placeholder)))
    };
    if uses(UNIVERSE_NAMES) {
        sources.push("{universe} from --universe or the project's experience");
    }
    if uses(PLACE_NAMES) {
        sources.push("{place} from --place-id or the project's place");
    }
    if uses(&["scope_id"]) {
        sources.push("{scope_id} from --scope");
    }
    if !sources.is_empty() {
        let _ = writeln!(text, "\nPath values: {}.", sources.join("; "));
    }
    if routes.iter().any(|route| route.paged()) {
        text.push_str(
            "Paged actions: -l N returns N items in total (100 per request), --all follows every page, --pages N stops after N, --cursor TOKEN goes on from the token of a list; \"more\": true means the list goes on.\n",
        );
    }
    if category == "config" {
        text.push_str(
            "\nREPOSITORY is InExperienceConfig (the experience's configs), DataStoresConfig, ExtendedServicesConfig, LeaderboardsConfig, ExperienceUserConfig, JourneysConfig, AntiCheatConfig, DataCaptureConfig or RecommendationServicesConfig.\n",
        );
    }
    if category == "place" {
        text.push_str(
            "\nPublishing validates the exact file bytes before upload (also for versionType=Saved). Before uploading, verify EditableImage, EditableMesh, PartOperation/UnionOperation, SurfaceAppearance and BaseWrap subclasses are unchanged from the destination. If changed or unverified, use Studio publishing: rbx publish. Renium does not perform that comparison or reject these types merely for being present. Local checks do not prove engine loading or player joins. For a local dry run, use rbx publish --open-cloud --file FILE --universe ID --place-id ID --dry-run. See RENIUM/publishing.md.\n",
        );
    }
    if routes
        .iter()
        .any(|route| route.operands.iter().any(Operand::user))
    {
        text.push_str("USER is an ID or a username.\n");
    }
    let mut aliases = Vec::new();
    aliases.extend(default_action(category).map(|action| format!("no action = {action}")));
    if named(category, "get").is_some() {
        aliases.push("show = get".to_string());
    }
    aliases.extend(
        ALIASES
            .iter()
            .filter(|(name, _, _)| *name == category)
            .map(|(_, alias, target)| format!("{alias} = {target}")),
    );
    aliases.push("camelCase names work too".to_string());
    let _ = writeln!(text, "Aliases: {}.", aliases.join(", "));
    text
}

/// A filter as it is typed, in the quotes that keep its own.
fn filter_option(example: &str) -> String {
    let quote = if example.contains('\'') { '"' } else { '\'' };
    format!("--filter {quote}{example}{quote}")
}

fn placeholders(path: &str) -> impl Iterator<Item = &str> {
    path.split('{')
        .skip(1)
        .filter_map(|part| part.split_once('}').map(|(name, _)| name))
}

pub(super) fn run(
    category: &str,
    access: &Access,
    mut args: RouteArgs,
    shape: impl FnOnce(&mut Value),
) -> Result<Value> {
    let action = resolve_action(category, args.action.as_deref())?;
    let route = find_route(category, action)?;
    let options = args.analysis.clone();
    if category == "data"
        && action == "get"
        && (args.values.len() > 2
            || args
                .values
                .last()
                .is_some_and(|k| k.contains("..") && k.contains('{'))
            || options.reduce())
    {
        return analysis::bulk(access, args);
    }
    let shapes = options.compact || options.nonzero || options.summary || options.reduce();
    let shape_metrics = category == "analytics" && shapes;
    if shape_metrics
        && (!options
            .group_by
            .iter()
            .all(|v| matches!(v.as_str(), "day" | "hour"))
            || options.group_by.len() > 1)
    {
        bail!("Use `rbx oc analytics metrics --group-by day` or --group-by hour")
    }
    let metric = args
        .field
        .iter()
        .find_map(|f| f.strip_prefix("metric="))
        .map(str::to_string);
    let prefix_hint = if category == "data" && action == "entries" {
        args.filter.as_deref().and_then(|f| f.trim().strip_prefix("id.startsWith(\"")?.strip_suffix("\")"))
            .filter(|prefix|!prefix.contains('/'))
            .map(|prefix|format!("Entry IDs include the scope. Try `rbx oc data entries {} --filter 'id.startsWith(\"{}/{prefix}\")' --all`",args.values.first().map_or("STORE",String::as_str),args.scope.as_deref().unwrap_or("global")))
    } else {
        None
    };
    for (operand, value) in route.operands.iter().zip(&mut args.values) {
        if operand.user() {
            *value = user_id(value)?;
        }
    }
    let values = args.values.clone();
    let filtered = route.filter.filter(|_| args.filter.is_some());
    let explained = |error: anyhow::Error| match filtered {
        Some(example) if error.to_string().contains("HTTP 400") => {
            let example = filter_option(example);
            anyhow::anyhow!("{error:#}. This list takes filters like {example}")
        }
        _ => error,
    };
    let plan = Plan::new(args.limit, args.pages, args.all);
    let wait = args.wait;
    let wait_timeout = args.wait_timeout;
    let writes_file = args.output.is_some();
    let output = if route.paged() || shape_metrics {
        args.output.take()
    } else {
        None
    };
    let request = build_request(category, access.identity, args)?;
    let publishes = route.category == "place"
        && route.action == "publish"
        && request["query"]["versionType"] != "Saved";
    let (mut body, more) = match route.cursor {
        Some(token) => {
            let pager = Pager {
                size: route.limit,
                token,
                page: route.page,
                plan,
            };
            let fetch = |request: &Value| Ok(access.send(request.clone())?["body"].take());
            let pages = pager.collect(request, fetch).map_err(explained)?;
            (pages.body, pages.more)
        }
        None => (access.send(request)?["body"].take(), false),
    };
    if body.is_null() || body.as_object().is_some_and(Map::is_empty) {
        body = completed(route, access.identity, &values);
    }
    if let Some(hint) = prefix_hint
        && !more
        && body["dataStoreEntries"]
            .as_array()
            .is_none_or(Vec::is_empty)
    {
        body["note"] = json!(hint);
    }
    if route.category == "universe"
        && route.action == "get"
        && !writes_file
        && let Some(universe) = access.identity.game_id
        && let Some(object) = body.as_object_mut()
        && let Some(counts) = super::discovery::live_counts(universe)
    {
        object.extend(counts);
    }
    if publishes
        && let Some(version) = body.get("versionNumber").and_then(Value::as_u64)
        && let Some(place) = access.identity.place_id
    {
        super::discovery::report_live(
            &mut body,
            access.identity,
            access.key_env,
            place,
            version,
            super::discovery::LIVE_WAIT_DEFAULT_SECONDS,
        );
    }
    if wait {
        body = wait_for_async_route(
            route,
            body,
            wait_timeout,
            |path| Ok(access.send(json!({ "method": "GET", "path": path }))?["body"].take()),
            std::thread::sleep,
        )?;
    }
    if let Some((path, _)) = async_poll_path(route, &body)
        && let Some(id) = path.rsplit('/').next()
    {
        let poll = match category {
            "analytics" => Some(format!(
                "analytics {}-operation {id}",
                if path.contains("/metrics/") {
                    "metrics"
                } else {
                    "dimension"
                }
            )),
            "asset" => Some(format!("asset operation {id}")),
            _ => None,
        };
        if let Some(poll) = poll {
            body["next"] = json!(format!("rbx oc {poll} --wait"));
        }
    }
    if shape_metrics {
        body = analysis::metrics(body, metric, &options);
    }
    shape(&mut body);
    match output {
        Some(path) => write_output(&path, &body, more),
        None => Ok(body),
    }
}

fn async_poll_path(route: &Route, body: &Value) -> Option<(String, bool)> {
    let raw_path = body.get("path").and_then(Value::as_str);
    if route.category == "asset" {
        if body.get("done").and_then(Value::as_bool) == Some(true) {
            return None;
        }
        let op_id = body
            .get("operationId")
            .and_then(Value::as_str)
            .or_else(|| raw_path.and_then(|path| path.strip_prefix("operations/")))?;
        return Some((format!("/assets/v1/operations/{op_id}"), false));
    }
    if route.category == "luau" && matches!(route.action, "run" | "run-version" | "task") {
        let path = raw_path?;
        let trimmed = path.trim_start_matches('/');
        let full = if trimmed.starts_with("cloud/v2/") {
            format!("/{trimmed}")
        } else {
            format!("/cloud/v2/{trimmed}")
        };
        return Some((full, true));
    }
    if body.get("done").and_then(Value::as_bool) == Some(false) {
        let path = raw_path?;
        if route.category == "analytics" {
            let path = path.trim_start_matches('/');
            let path = path.strip_prefix("analytics-query-api/").unwrap_or(path);
            return Some((format!("/analytics-query-api/{path}"), false));
        }
        let trimmed = path.trim_start_matches('/');
        let full = if trimmed.starts_with("cloud/v2/") {
            format!("/{trimmed}")
        } else {
            format!("/cloud/v2/{trimmed}")
        };
        return Some((full, false));
    }
    None
}

fn async_state_complete(body: &Value, is_luau_task: bool) -> bool {
    if is_luau_task {
        matches!(
            body.get("state").and_then(Value::as_str),
            Some("COMPLETE" | "FAILED" | "CANCELLED")
        )
    } else {
        body.get("done").and_then(Value::as_bool) == Some(true)
    }
}

fn wait_for_async_route(
    route: &Route,
    mut body: Value,
    timeout_seconds: f64,
    mut fetch: impl FnMut(&str) -> Result<Value>,
    mut sleep: impl FnMut(std::time::Duration),
) -> Result<Value> {
    let Some((poll_path, is_luau_task)) = async_poll_path(route, &body) else {
        return Ok(body);
    };
    let timeout = if timeout_seconds.is_finite() && timeout_seconds > 0.0 {
        timeout_seconds.min(600.0)
    } else {
        120.0
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs_f64(timeout);
    let mut interval_ms = 500u64;
    let mut polls = 0usize;
    while !async_state_complete(&body, is_luau_task) {
        if std::time::Instant::now() >= deadline {
            body["waited"] = json!(format!("not finished after {timeout:.0}s"));
            return Ok(body);
        }
        sleep(std::time::Duration::from_millis(interval_ms));
        interval_ms = (interval_ms * 2).min(2000);
        polls += 1;
        body = fetch(&poll_path)?;
        if polls > 1000 {
            bail!(
                "Exceeded poll limit waiting for rbx oc {} {} ({poll_path})",
                route.category,
                route.action
            );
        }
    }
    if is_luau_task
        && let Ok(logs) = fetch(&format!("{poll_path}/logs"))
        && let Some(entries) = logs.get("luauExecutionSessionTaskLogs")
        && let Some(object) = body.as_object_mut()
    {
        object.insert("logs".to_string(), entries.clone());
    }
    Ok(body)
}

/// What a request that answered with no body did, so the result still says
/// which action ran and on what.
fn completed(route: &Route, identity: CloudIdentity, values: &[String]) -> Value {
    let mut result = Map::new();
    result.insert("ok".to_string(), Value::Bool(true));
    result.insert(
        "action".to_string(),
        Value::String(route.action.to_string()),
    );
    let names = placeholders(route.path).collect::<Vec<_>>();
    if let Some(universe) = identity.game_id
        && names.iter().any(|name| UNIVERSE_NAMES.contains(name))
    {
        result.insert("universeId".to_string(), json!(universe));
    }
    if let Some(place) = identity.place_id
        && names.iter().any(|name| PLACE_NAMES.contains(name))
    {
        result.insert("placeId".to_string(), json!(place));
    }
    for (operand, value) in route.operands.iter().zip(values) {
        result.insert(camel_case(operand.label), parse_value(value));
    }
    Value::Object(result)
}

fn camel_case(label: &str) -> String {
    label
        .split('_')
        .filter(|part| !part.is_empty())
        .enumerate()
        .map(|(index, part)| {
            let lower = part.to_ascii_lowercase();
            if index == 0 {
                lower
            } else {
                let mut characters = lower.chars();
                characters.next().map_or_else(String::new, |first| {
                    first.to_ascii_uppercase().to_string() + characters.as_str()
                })
            }
        })
        .collect()
}

pub(super) fn write_output(path: &str, body: &Value, more: bool) -> Result<Value> {
    let path = absolute_path(Path::new(path));
    let bytes = serde_json::to_vec(body)?;
    atomic_write_file(&path, &bytes)?;
    let mut result = json!({ "file": path, "bytes": bytes.len() });
    if more {
        result["more"] = Value::Bool(true);
    }
    Ok(result)
}

fn build_request(category: &str, identity: CloudIdentity, args: RouteArgs) -> Result<Value> {
    let action = resolve_action(category, args.action.as_deref())?;
    let route = find_route(category, action)?;
    if let [id] = args.values.as_slice() {
        match (category, action) {
            ("universe", "get") => bail!("Use `rbx oc --universe {id} universe get`"),
            ("place", "get" | "history") => bail!("Use `rbx oc --place-id {id} place {action}`"),
            _ => {}
        }
    }
    let needed = route.operands.iter().filter(|operand| !operand.optional());
    if !(needed.count()..=route.operands.len()).contains(&args.values.len()) {
        let (given, takes_fields) = (
            args.values.len(),
            !matches!(route.body_mode, BodyMode::None | BodyMode::Raw(_)),
        );
        let more = given > route.operands.len() && takes_fields;
        bail!(
            "Expected: rbx oc {category} {}, not {given} value{}{}",
            route.usage(),
            if given == 1 { "" } else { "s" },
            if more {
                "; everything else it takes goes as --field NAME=VALUE"
            } else {
                ""
            }
        );
    }

    let mut parts = RequestParts {
        path: Map::new(),
        query: assignments(&args.query)?,
        body: Map::new(),
        root_body: None,
        filter: args.filter,
        form: assignments(&args.form)?,
        files: Map::new(),
        raw_file: None,
    };
    // A query preset is the route's default; a `-q` value for the same name wins.
    for preset in route.presets {
        match preset.target {
            Target::Query(name) if parts.query.contains_key(name) => {}
            target => assign_target(target, preset.value, &mut parts)?,
        }
    }
    for (operand, value) in route.operands.iter().zip(&args.values) {
        assign_target(operand.target, value, &mut parts)?;
    }
    for field in &args.field {
        if parts.root_body.is_some() {
            bail!("Root body values cannot be combined with --field");
        }
        let (name, value) = assignment(field)?;
        insert_nested(&mut parts.body, name, value)?;
    }
    if route.category == "notification" && route.action == "send" {
        let universe = identity.game_id.context(
            "No universe ID is available. Run this in a Renium experience or pass --universe ID",
        )?;
        insert_nested(
            &mut parts.body,
            "source.universe",
            Value::String(format!("universes/{universe}")),
        )?;
    }
    if route.category == "team" && route.action == "stop-test" {
        let universe = identity.game_id.context(
            "No universe ID is available. Run this in a Renium experience or pass --universe ID",
        )?;
        parts.query.insert("gameId".to_string(), json!(universe));
    }
    let request_path = if route.path.contains("{scope_id}") {
        if route.category == "data" && args.scope.is_none() {
            route.path.replace("/scopes/{scope_id}", "")
        } else {
            parts.path.insert(
                "scope_id".to_string(),
                Value::String(args.scope.unwrap_or_else(|| "global".to_string())),
            );
            route.path.to_string()
        }
    } else {
        route.path.to_string()
    };
    if let (Some(limit), Some(name), None) = (args.limit, route.limit, route.cursor) {
        parts.query.insert(name.to_string(), json!(limit));
    }
    let filled = |name: &str| {
        parts.path.contains_key(name)
            || (UNIVERSE_NAMES.contains(&name) && identity.game_id.is_some())
            || (PLACE_NAMES.contains(&name) && identity.place_id.is_some())
    };
    if let Some(name) = placeholders(&request_path).find(|name| !filled(name)) {
        bail!(
            "rbx oc {} {} needs {{{name}}} for {request_path}: {}",
            route.category,
            route.action,
            placeholder_hint(name)
        );
    }
    if let (Some(cursor), Some(name)) = (args.cursor, route.cursor) {
        parts.query.insert(name.to_string(), Value::String(cursor));
    }
    if let Some(filter) = parts.filter {
        parts.query.insert(
            if route.category == "server" {
                "Filter"
            } else {
                "filter"
            }
            .to_string(),
            Value::String(filter),
        );
    }
    merge_assignments(&mut parts.files, &args.file)?;
    absolutize_files(&mut parts.files)?;
    let raw_file = parts.raw_file.map(|path| checked_file(&path)).transpose()?;
    let (body, json_parts, content_type) = match route.body_mode {
        BodyMode::None => (None, Map::new(), None),
        BodyMode::Json(content_type) => (
            if let Some(root_body) = parts.root_body {
                Some(root_body)
            } else if matches!(route.method, "POST" | "PUT" | "PATCH") || !parts.body.is_empty() {
                Some(Value::Object(parts.body))
            } else {
                None
            },
            Map::new(),
            content_type,
        ),
        BodyMode::Multipart(part) => {
            let part = part.map(|part| (part.to_string(), Value::Object(parts.body)));
            (None, part.into_iter().collect(), None)
        }
        BodyMode::Raw(content_type) => (None, Map::new(), Some(content_type)),
    };
    // Place uploads derive the default MIME type from the validated file bytes.
    let content_type = if route.category == "place" && route.action == "publish" {
        None
    } else {
        content_type
    };
    Ok(json!({
        "method": route.method,
        "path": request_path,
        "pathParams": parts.path,
        "query": parts.query,
        "body": body,
        "form": parts.form,
        "jsonParts": json_parts,
        "files": parts.files,
        "rawFile": raw_file,
        "contentType": args.content_type.as_deref().or(content_type),
        "ifMatch": args.if_match,
        "outputFile": args.output.map(|path| absolute_path(Path::new(&path)).display().to_string()),
    }))
}

pub(super) fn list(mut args: RoutesArgs) -> Result<Value> {
    if let Some(category) = &mut args.category {
        let job = (JOBS.iter()).find(|(words, _)| words.contains(&category.as_str()));
        if let Some((_, meant)) = job {
            *category = meant[0].to_string();
        }
        if !ROUTES.iter().any(|route| route.category == *category) {
            bail!("Unknown Open Cloud category '{category}'; `rbx oc routes` lists them");
        }
    }
    let mut result = Map::new();
    if args.category.is_none() && crate::app::output::compact_text_output() {
        // The whole catalog is a reference dump; the category list is the
        // index agents need before `rbx oc CATEGORY --help`.
        for route in ROUTES.iter() {
            let count = result
                .entry(route.category.to_string())
                .or_insert_with(|| json!(0));
            *count = json!(count.as_u64().unwrap_or(0) + 1);
        }
        return Ok(Value::Object(result));
    }
    for route in ROUTES.iter().filter(|route| {
        args.category
            .as_deref()
            .is_none_or(|value| value == route.category)
    }) {
        result
            .entry(route.category.to_string())
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .expect("route category is always an array")
            .push(Value::String(route.usage()));
    }
    Ok(Value::Object(result))
}

fn available_error(category: &str, action: &str) -> String {
    let mut seen = std::collections::HashSet::new();
    let actions = category_actions(category).filter(|action| seen.insert(*action));
    format!(
        "Unknown {category} action '{action}'. Available: {}; `rbx oc {category} --help` shows each with its values, method and path",
        actions.collect::<Vec<_>>().join(", ")
    )
}

fn assign_target(target: Target, value: &str, parts: &mut RequestParts) -> Result<()> {
    let text = || Value::String(value.to_string());
    match target {
        Target::Path(name) => {
            parts.path.insert(name.to_string(), text());
        }
        Target::Query(name) => {
            let value = match parse_value(value) {
                list @ Value::Array(_) => list,
                _ => text(),
            };
            parts.query.insert(name.to_string(), value);
        }
        Target::Filter(words) => {
            let words = words.replace("{}", value);
            parts.filter = Some(match parts.filter.take() {
                Some(filter) => format!("{words} && {filter}"),
                None => words,
            });
        }
        Target::Body(name) => insert_nested(&mut parts.body, name, text())?,
        Target::TypedBody(name) => insert_nested(&mut parts.body, name, parse_value(value))?,
        Target::BodyList(name) => {
            let values = value.split(',').filter(|value| !value.is_empty());
            insert_nested(&mut parts.body, name, values.collect())?;
        }
        Target::RootBody => parts.root_body = Some(parse_value(value)),
        Target::Form(name) => {
            parts.form.insert(name.to_string(), text());
        }
        Target::File(name) => {
            parts.files.insert(name.to_string(), text());
        }
        Target::RawFile => parts.raw_file = Some(value.to_string()),
        Target::PathBody {
            parameter,
            field,
            prefix,
        } => {
            parts.path.insert(parameter.to_string(), text());
            insert_nested(&mut parts.body, field, json!(format!("{prefix}{value}")))?;
        }
        Target::AssetVersion {
            asset_parameter,
            field,
        } => {
            let asset = parts.path[asset_parameter].as_str().unwrap_or_default();
            let version = json!(format!("assets/{asset}/versions/{value}"));
            parts.form.insert(field.to_string(), version);
        }
    }
    Ok(())
}

/// The ID of the user a value names, asked for by username when it is not one.
pub(crate) fn user_id(value: &str) -> Result<String> {
    let name = value.strip_prefix("users/").unwrap_or(value);
    if name.bytes().all(|byte| byte.is_ascii_digit()) {
        return Ok(name.to_string());
    }
    let found = agent()
        .post("https://users.roblox.com/v1/usernames/users")
        .send_json(json!({ "usernames": [name], "excludeBannedUsers": false }))
        .map_err(Box::new)?;
    let found = read_response(found).map_err(anyhow::Error::msg)?.body;
    let id = found.pointer("/data/0/id").and_then(Value::as_u64);
    id.map(|id| id.to_string())
        .with_context(|| format!("No Roblox user is named {name}"))
}

fn checked_file(path: &str) -> Result<String> {
    let path = absolute_path(Path::new(path));
    if !path.is_file() {
        bail!("File does not exist: {}", path.display());
    }
    Ok(path.display().to_string())
}

fn insert_nested(map: &mut Map<String, Value>, path: &str, value: Value) -> Result<()> {
    let mut parts = path.split('.').peekable();
    let mut current = map;
    while let Some(part) = parts.next() {
        if part.is_empty() {
            bail!("Field path '{path}' contains an empty name");
        }
        if parts.peek().is_none() {
            current.insert(part.to_string(), value);
            return Ok(());
        }
        let entry = current
            .entry(part.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        current = entry
            .as_object_mut()
            .with_context(|| format!("Field path '{path}' overlaps a scalar field"))?;
    }
    bail!("Field names cannot be empty")
}

#[cfg(test)]
mod tests {

    use super::*;

    fn args(action: &str, values: &[&str]) -> RouteArgs {
        RouteArgs {
            action: Some(action.to_string()),
            values: values.iter().map(|value| (*value).to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn place_publish_route_validates_saved_and_published_uploads_without_network() {
        use rbx_dom_weak::{InstanceBuilder, WeakDom};
        let root = crate::tests::support::temp_dir("place-route-validation");
        // A misleading extension must not determine the outgoing MIME type.
        let file = root.join("place.rbxl");
        std::fs::write(&file, b"").unwrap();
        let path = file.to_str().unwrap();
        for saved in [false, true] {
            let mut options = args("publish", &[path]);
            if saved {
                options.query.push("versionType=Saved".into());
            }
            let request = build_request(
                "place",
                CloudIdentity {
                    game_id: Some(123),
                    place_id: Some(456),
                },
                options,
            )
            .unwrap();
            let body = || {
                super::super::transport::upload_body(
                    request["method"].as_str().unwrap(),
                    request["path"].as_str().unwrap(),
                    request["rawFile"].as_str(),
                    request["contentType"].as_str(),
                )
            };
            let dom = WeakDom::new(
                InstanceBuilder::new("DataModel").with_child(InstanceBuilder::new("Part")),
            );
            let mut xml = Vec::new();
            rbx_xml::to_writer(
                &mut xml,
                &dom,
                dom.root().children(),
                rbx_xml::EncodeOptions::new(),
            )
            .unwrap();
            std::fs::write(&file, &xml).unwrap();
            let (mime, checked) = body().unwrap().unwrap();
            assert_eq!(mime, "application/xml");
            assert_eq!(checked, xml);

            for (class, property) in [("Camera", "ViewStretch"), ("UnionOperation", "Name")] {
                let instance = if class == "Camera" {
                    InstanceBuilder::new(class).with_property(property, 1.0f64)
                } else {
                    InstanceBuilder::new(class)
                };
                let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_child(instance));
                let old_database = rbx_reflection::ReflectionDatabase::new();
                let mut bytes = Vec::new();
                rbx_binary::Serializer::new()
                    .reflection_database(&old_database)
                    .serialize(&mut bytes, &dom, dom.root().children())
                    .unwrap();
                std::fs::write(&file, &bytes).unwrap();
                if class == "Camera" {
                    let error = body().unwrap_err();
                    assert!(error.contains(class), "{error}");
                    assert!(error.contains("before upload"), "{error}");
                } else {
                    let (mime, checked) = body().unwrap().unwrap();
                    assert_eq!(mime, "application/octet-stream");
                    assert_eq!(checked, bytes);
                }
            }
            std::fs::write(&file, b"<roblox!").unwrap();
            assert!(body().unwrap_err().contains("Invalid binary place file"));
        }
    }

    #[test]
    fn native_requests_bind_identity_and_values() {
        let identity = CloudIdentity {
            game_id: Some(123),
            place_id: Some(456),
        };

        for (category, action, selector) in [
            ("universe", "get", "--universe"),
            ("place", "history", "--place-id"),
        ] {
            let error = build_request(category, identity, args(action, &["789"])).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains(&format!("{selector} 789 {category} {action}"))
            );
        }
        let request = build_request(
            "data",
            identity,
            args("upsert", &["Players", "42", r#"{"coins":7}"#]),
        )
        .unwrap();
        assert_eq!(
            request,
            json!({
                "method": "PATCH",
                "path": "/cloud/v2/universes/{universe}/data-stores/{data_store_id}/entries/{entry_id}",
                "pathParams": {"data_store_id":"Players", "entry_id":"42"},
                "query": {"allowMissing":"true"},
                "body": {"value":{"coins":7}},
                "form": {}, "jsonParts": {}, "files": {}, "rawFile": null,
                "contentType": null, "ifMatch": null, "outputFile": null
            })
        );

        let mut scoped = args("get", &["Players", "42"]);
        scoped.scope = Some("profile".to_string());
        let request = build_request("data", identity, scoped).unwrap();
        assert_eq!(
            request["path"],
            "/cloud/v2/universes/{universe}/data-stores/{data_store_id}/scopes/{scope_id}/entries/{entry_id}"
        );
        assert_eq!(request["pathParams"]["scope_id"], "profile");

        let request =
            build_request("notification", identity, args("send", &["42", "daily"])).unwrap();
        assert_eq!(
            request["body"],
            json!({
                "source":{"universe":"universes/123"},
                "payload":{"messageId":"daily"}
            })
        );

        let request = build_request("asset", identity, args("rollback", &["99", "3"])).unwrap();
        assert_eq!(request["body"], Value::Null);
        assert_eq!(request["form"]["assetVersion"], "assets/99/versions/3");

        let mut search = args("search", &[]);
        search.cursor = Some("next".to_string());
        let request = build_request("asset", identity, search).unwrap();
        assert_eq!(request["query"], json!({"pageToken":"next"}));

        let mut servers = args("list", &["7"]);
        servers.cursor = Some("page".to_string());
        servers.filter = Some("State=Running".to_string());
        let request = build_request("server", identity, servers).unwrap();
        assert_eq!(
            request["query"],
            json!({"PageToken":"page","Filter":"State=Running"})
        );

        let mut logs = args("logs", &["42"]);
        logs.filter = Some("place == 'places/7'".to_string());
        let request = build_request("restriction", identity, logs).unwrap();
        assert_eq!(
            request["query"],
            json!({"filter":"user == 'users/42' && place == 'places/7'"})
        );
        let request = build_request("restriction", identity, args("logs", &[])).unwrap();
        assert_eq!(request["query"], json!({}));

        let request =
            build_request("universe", identity, args("message", &["1.50", "[1]"])).unwrap();
        assert_eq!(request["body"], json!({"topic":"1.50", "message":"[1]"}));

        let mut queue = args("queue-read", &["jobs"]);
        queue.limit = Some(30);
        let request = build_request("memory", identity, queue).unwrap();
        assert_eq!(request["query"], json!({"count":30}));

        let mut badge = args("create", &[]);
        badge.form = vec!["name=Example".to_string()];
        let request = build_request("badge", identity, badge).unwrap();
        assert_eq!(request["form"], json!({"name":"Example"}));
        assert_eq!(request["body"], Value::Null);

        let mut permissions = args("permissions", &[]);
        permissions.field = vec![
            "subjectType=User".to_string(),
            "subjectId=42".to_string(),
            "action=Use".to_string(),
            "requests=[{\"assetId\":99}]".to_string(),
        ];
        let request = build_request("asset", identity, permissions).unwrap();
        assert_eq!(request["contentType"], "application/json-patch+json");
        assert_eq!(
            request["body"],
            json!({
                "subjectType":"User",
                "subjectId":42,
                "action":"Use",
                "requests":[{"assetId":99}]
            })
        );

        let file = crate::tests::support::source_dir().join("Cargo.toml");
        let request = build_request(
            "asset",
            identity,
            args(
                "create",
                &[
                    "Model",
                    "Example",
                    "Example asset",
                    &file.display().to_string(),
                ],
            ),
        )
        .unwrap();
        assert_eq!(request["body"], Value::Null);
        assert_eq!(request["jsonParts"]["request"]["assetType"], "Model");
        assert_eq!(
            Path::new(request["files"]["fileContent"].as_str().unwrap()),
            file
        );

        let request = build_request(
            "place",
            identity,
            args("publish", &[&file.display().to_string()]),
        )
        .unwrap();
        assert_eq!(Path::new(request["rawFile"].as_str().unwrap()), file);
        assert!(request["contentType"].is_null());

        let request = build_request(
            "localization",
            identity,
            args("automatic-set", &["fr", "true"]),
        )
        .unwrap();
        assert_eq!(request["body"], true);
    }

    /// What each operation sends, as `requests.txt` has it. Where one is meant
    /// to change, the failure shows the lines to put there.
    #[test]
    fn every_operation_sends_what_it_always_did() {
        let file = crate::tests::support::temp_dir("requests").join("a.json");
        std::fs::write(&file, "{}").unwrap();
        let file = file.to_str().unwrap();
        let identity = CloudIdentity {
            game_id: Some(10),
            place_id: Some(20),
        };
        let sent = ROUTES.iter().map(|route| {
            let mut args = args(route.action, &[]);
            for operand in route.operands {
                let value = match operand.target {
                    Target::File(_) | Target::RawFile => file,
                    Target::TypedBody(_) | Target::RootBody => r#"{"typed":1}"#,
                    Target::BodyList(_) => "one,two",
                    _ => operand.label,
                };
                args.values.push(value.to_string());
            }
            args.field = match route.body_mode {
                _ if route
                    .operands
                    .iter()
                    .any(|operand| matches!(operand.target, Target::RootBody)) =>
                {
                    Vec::new()
                }
                BodyMode::None | BodyMode::Raw(_) => Vec::new(),
                _ if matches!(route.method, "GET" | "DELETE") => Vec::new(),
                _ => vec!["more.field=[1]".to_string()],
            };
            let usage = route.usage();
            let request = build_request(route.category, identity, args)
                .unwrap_or_else(|error| panic!("{} {usage}: {error:#}", route.category));
            let mut line = format!(
                "{} {usage} | {} {}",
                route.category,
                request["method"].as_str().unwrap(),
                request["path"].as_str().unwrap()
            );
            for (name, value) in request.as_object().unwrap() {
                let empty = value.is_null() || value.as_object().is_some_and(Map::is_empty);
                if !empty && !matches!(name.as_str(), "method" | "path") {
                    line += &format!(" {name}={value}").replace(&json!(file).to_string(), "FILE");
                }
            }
            line
        });
        let sent = sent.collect::<Vec<_>>();
        let known = include_str!("routes/requests.txt")
            .lines()
            .collect::<Vec<_>>();
        let new = sent.iter().filter(|line| !known.contains(&line.as_str()));
        let gone = known
            .iter()
            .filter(|line| !sent.iter().any(|sent| sent == *line));
        let [new, gone] = [
            new.cloned().collect::<Vec<_>>(),
            gone.map(|line| line.to_string()).collect(),
        ]
        .map(|lines| lines.join("\n"));
        assert!(
            new.is_empty() && gone.is_empty(),
            "not in requests.txt:\n{new}\nonly in requests.txt:\n{gone}"
        );
    }

    #[test]
    fn an_operation_takes_its_own_options_and_no_others() {
        let with = |set: fn(&mut RouteArgs)| {
            let mut args = RouteArgs::default();
            set(&mut args);
            args
        };
        let all = || with(|args| args.all = true);
        let filter = || with(|args| args.filter = Some("x".into()));
        let select = || with(|args| args.analysis.select.push("x".into()));
        for (category, action, args, told) in [
            (
                "place",
                "history",
                filter(),
                "`rbx oc place history` has no --filter; it takes --limit N, --all, --pages N, --cursor TOKEN, --query NAME=VALUE, --output PATH",
            ),
            ("restriction", "list", filter(), "has no --filter"),
            ("restriction", "logs", filter(), ""),
            ("restriction", "list", select(), "has no --select"),
            ("data", "get", select(), ""),
            (
                "universe",
                "message",
                all(),
                "`rbx oc universe message TOPIC MESSAGE` has no --all; it takes --field NAME=VALUE, ",
            ),
            (
                "universe",
                "migrate",
                all(),
                "has no --all; it takes --preview, ",
            ),
            (
                "badge",
                "create",
                with(|args| args.field.push("name=x".into())),
                "has no --field; it takes --form NAME=VALUE, --file NAME=PATH, ",
            ),
            (
                "asset",
                "get",
                with(|args| args.wait = true),
                "has no --wait",
            ),
            ("asset", "create", with(|args| args.wait = true), ""),
            ("product", "list", all(), ""),
            ("experiment", "list", all(), ""),
            ("config", "revisions", all(), ""),
            ("localization", "entries", all(), ""),
        ] {
            let error = check_options(category, action, &args, &[]).err();
            let error = error.map(|error| error.to_string()).unwrap_or_default();
            assert_eq!(
                error.is_empty(),
                told.is_empty(),
                "{category} {action}: {error}"
            );
            assert!(error.contains(told), "{error}");
        }
    }

    #[test]
    fn a_category_without_an_action_reads_what_needs_no_values() {
        for (category, typed, action) in [
            ("place", None, "get"),
            ("restriction", None, "list"),
            ("server", None, "list"),
            ("data", None, "stores"),
            ("data", Some("list"), "stores"),
            ("place", Some("versions"), "history"),
            ("badge", Some("show"), "get"),
            ("place", Some("instanceGet"), "instance-get"),
        ] {
            assert_eq!(resolve_action(category, typed).unwrap(), action);
        }
        let error = resolve_action("group", None).unwrap_err().to_string();
        assert!(error.contains("needs an ACTION: get, "), "{error}");
        let error = available_error("product", "sell");
        assert!(
            error.contains("Available: list, get, create, update;"),
            "{error}"
        );
        for (typed, category) in [("bans", "restriction"), ("badge", "badge")] {
            let category_of = Some(typed.to_string());
            let listed = list(RoutesArgs {
                category: category_of,
            })
            .unwrap();
            assert!(listed[category].is_array(), "{listed}");
        }
    }

    #[test]
    fn place_publish_defaults_to_a_published_version_unless_told_otherwise() {
        let identity = CloudIdentity {
            game_id: Some(123),
            place_id: Some(456),
        };
        let file = crate::tests::support::source_dir().join("Cargo.toml");
        let path = file.display().to_string();
        let request = build_request("place", identity, args("publish", &[&path])).unwrap();
        assert_eq!(request["query"], json!({"versionType": "Published"}));
        let mut saved = args("publish", &[&path]);
        saved.query = vec!["versionType=Saved".to_string()];
        let request = build_request("place", identity, saved).unwrap();
        assert_eq!(request["query"], json!({"versionType": "Saved"}));
    }
}
