//! Live game servers: a place's running servers at a glance, a job found by
//! its ID, and filters for server logs.
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::num::NonZeroUsize;

use anyhow::{Context, Result, bail};
use clap::Args;
use serde_json::{Map, Value, json};

use super::paging::{PAGE_SIZE, Pager, Plan};
use super::routes::{Access, RouteArgs, check_options, resolve_action, write_output};

/// Pages of 100 servers read when the command does not say.
const SERVER_PAGES: NonZeroUsize = NonZeroUsize::new(10).unwrap();
/// In place of a version, the servers that run on any of them.
const ANY_VERSION: &str = "-";
const ACTIVE: &str = "status == \"active\"";
const LIST_PATH: &str =
    "/server-management/v1/universes/{universe}/places/{place}/versions/{version}/game-servers";
/// Log severities follow `Enum.MessageType`.
const SEVERITIES: &[&str] = &["output", "info", "warning", "error"];

#[derive(Args)]
pub(super) struct ServerArgs {
    #[command(flatten)]
    route: RouteArgs,
    #[arg(
        long,
        help = "Leave out servers that have shut down (list, find, logs)"
    )]
    active: bool,
    #[arg(
        long,
        value_name = "TEXT",
        allow_hyphen_values = true,
        help = "Keep log lines whose message or stack contains TEXT, ignoring case (logs)"
    )]
    grep: Option<String>,
    #[arg(
        long,
        value_name = "LEVEL",
        value_delimiter = ',',
        help = "Keep log lines of these severities (comma-separated or repeated): error, warning, info, output (logs)"
    )]
    severity: Vec<String>,
}

impl ServerArgs {
    pub(super) fn reads_only(&self) -> bool {
        self.route.output.is_none()
            && (self.route.action.as_deref() == Some("find")
                || super::routes::reads_only("server", &self.route))
    }
}

pub(super) struct ServerCommand {
    action: &'static str,
    args: ServerArgs,
    severities: Option<Vec<u64>>,
}

/// Checks the action and its flags before any key or network work.
pub(super) fn prepare(mut args: ServerArgs) -> Result<ServerCommand> {
    let action = resolve_action("server", args.route.action.as_deref())?;
    args.route.action = Some(action.to_string());
    let more = [
        ("--active", args.active),
        ("--grep", args.grep.is_some()),
        ("--severity", !args.severity.is_empty()),
    ];
    check_options("server", action, &args.route, &more)?;
    if action == "find" && args.route.values.len() != 1 {
        bail!("Expected: rbx oc server find JOB");
    }
    let severities = (!args.severity.is_empty())
        .then(|| parse_severities(&args.severity))
        .transpose()?;
    Ok(ServerCommand {
        action,
        args,
        severities,
    })
}

pub(super) fn run(access: &Access, command: ServerCommand) -> Result<Value> {
    let ServerCommand {
        action,
        args,
        severities,
    } = command;
    let ServerArgs {
        mut route,
        active,
        grep,
        ..
    } = args;
    let (grep, severities) = (grep.as_deref(), severities.as_deref());
    let result = match action {
        "find" => find(access, &route.values[0], active)?,
        "logs" if route.values.len() != 2 || active || version_of(&route).is_none() => {
            server_logs(access, &route, active, grep, severities)?
        }
        "logs" => {
            return super::routes::run("server", access, route, |body| {
                filter_logs(body, grep, severities);
            });
        }
        "list" if route.values.is_empty() => {
            route.values.push(ANY_VERSION.to_string());
            if route.limit.is_none() && !route.all {
                route.pages.get_or_insert(SERVER_PAGES);
            }
            let place = access.identity.place_id;
            return super::routes::run("server", access, route, |body| {
                *body = summarize(body, place);
            });
        }
        "list" if active => {
            route.filter = Some(match route.filter {
                Some(filter) => format!("{filter} && {ACTIVE}"),
                None => ACTIVE.to_string(),
            });
            return super::routes::run("server", access, route, |_| {});
        }
        _ => return super::routes::run("server", access, route, |_| {}),
    };
    match route.output {
        Some(path) => write_output(&path, &result, false),
        None => Ok(result),
    }
}

/// The version `rbx oc server logs` is given in front of the jobs.
fn version_of(route: &RouteArgs) -> Option<u64> {
    route.values.first()?.parse().ok()
}

/// The logs of the jobs given, or of all servers of a version, or without one
/// of those that run now on any, their entries grouped.
fn server_logs(
    access: &Access,
    route: &RouteArgs,
    active: bool,
    grep: Option<&str>,
    severities: Option<&[u64]>,
) -> Result<Value> {
    let version = version_of(route);
    let wanted = &route.values[usize::from(version.is_some())..];
    let mut more = false;
    let mut jobs = Vec::new();
    if let Some(version) = version.filter(|_| !wanted.is_empty() && !active) {
        jobs.extend(wanted.iter().map(|job| (version, job.clone())));
    } else {
        let pages = route.pages.or((!route.all).then_some(SERVER_PAGES));
        let pager = Pager {
            size: Some("MaxPageSize"),
            token: "PageToken",
            page: PAGE_SIZE,
            plan: Plan::new(None, pages, route.all),
        };
        let filter = (active || version.is_none() && wanted.is_empty()).then_some(ACTIVE);
        let of_version = version.map_or(ANY_VERSION.to_string(), |version| version.to_string());
        let live = pager.collect(servers_request(of_version, filter), |request| {
            Ok(access.send(request.clone())?["body"].take())
        })?;
        more = live.more;
        let servers = live.body["gameServers"].as_array().into_iter().flatten();
        let servers = servers.filter_map(|server| {
            let job = server["jobId"].as_str()?.to_string();
            Some((version.unwrap_or_else(|| place_version(server)), job))
        });
        jobs.extend(servers.filter(|(_, job)| wanted.is_empty() || wanted.contains(job)));
    }
    // The newest versions come first where not all jobs are read.
    jobs.sort_by(|left, right| (right.0, &left.1).cmp(&(left.0, &right.1)));
    jobs.dedup();
    let found = jobs.len();
    jobs.truncate(128);
    let mut groups = BTreeMap::new();
    let mut unavailable = Map::new();
    let mut truncated = Vec::new();
    let fetch = |(version, job): &(u64, String)| {
        let mut single = route.clone();
        single.output = None;
        single.values = vec![version.to_string(), job.clone()];
        super::routes::run("server", access, single, |body| {
            filter_logs(body, grep, severities)
        })
    };
    for ((version, job), response) in super::read_many(4, &jobs, fetch) {
        match response {
            Ok(body) => {
                if body["more"] == true
                    || body["nextPageToken"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
                {
                    truncated.push(job);
                }
                group_logs(&mut groups, (*version, job), &body);
            }
            Err(e) => {
                unavailable.insert(job.clone(), json!(format!("{e:#}")));
            }
        }
    }
    if !jobs.is_empty()
        && unavailable.len() == jobs.len()
        && let Some(error) = unavailable.values().next().and_then(Value::as_str)
    {
        bail!(
            "None of the {} servers' logs could be read: {error}",
            jobs.len()
        );
    }
    let mut versions = jobs.iter().map(|(version, _)| *version).collect::<Vec<_>>();
    versions.dedup();
    Ok(
        json!({"versions":versions,"found":found,"read":jobs.len()-unavailable.len(),"jobsTruncated":more||found>jobs.len(),"logsTruncated":truncated,"unavailable":unavailable,"groups":groups.into_values().collect::<Vec<_>>()}),
    )
}

fn group_logs(
    groups: &mut BTreeMap<(String, String), Value>,
    (version, job): (u64, &str),
    body: &Value,
) {
    for entry in body["gameServerLogs"].as_array().into_iter().flatten() {
        let key = (entry["severity"].to_string(), entry["message"].to_string());
        let group = groups
            .entry(key)
            .or_insert_with(|| json!({"example":entry,"count":0,"versions":[],"jobs":[]}));
        group["count"] = json!(group["count"].as_u64().unwrap_or(0) + 1);
        let jobs = group["jobs"].as_array_mut().unwrap();
        if jobs.last().is_none_or(|last| last != job) {
            jobs.push(json!(job));
        }
        group["affectedJobs"] = json!(jobs.len());
        let versions = group["versions"].as_array_mut().unwrap();
        if !versions.contains(&json!(version)) {
            versions.push(json!(version));
        }
    }
}

fn migration_progress(places: &[i64], forecast: &Value) -> Value {
    let mut remaining = Map::new();
    let mut done = true;
    for place in places {
        let item = &forecast["placeForecasts"][place.to_string()];
        done &= item["instancesImpacted"] == 0 && item["isNotInUniverse"] != true;
        remaining.insert(place.to_string(),json!({"servers":item["instancesImpacted"],"players":item["playersImpacted"],"versions":item["instancesPerVersion"],"latest":item["latestPlaceVersion"],"unavailable":item.is_null()||item["isNotInUniverse"]==true}));
    }
    json!({"complete":done,"remaining":remaining})
}

fn failed_migrations(places: &[i64], previous: &Value, current: &Value) -> Vec<Value> {
    let mut failed = Vec::new();
    for (job, restart) in current["restartStatuses"].as_object().into_iter().flatten() {
        if previous["restartStatuses"].get(job).is_some() {
            continue;
        }
        for id in places {
            let report = &restart["placeRestartStatuses"][id.to_string()];
            let state = report["state"]
                .as_str()
                .or_else(|| report["status"].as_str())
                .unwrap_or_default();
            if state.to_ascii_lowercase().contains("fail")
                || state == "CANCELLED"
                || !report["error"].is_null()
            {
                failed.push(json!({"place":id,"versions":report["filter"]["versions"],"time":report["startTime"],"state":state,"error":report["error"]}));
            }
        }
    }
    failed
}

pub(super) fn migrate(access: &Access, route: &RouteArgs) -> Result<Value> {
    let places = route
        .values
        .iter()
        .map(|v| {
            v.parse::<i64>()
                .ok()
                .filter(|v| *v > 0)
                .context("Run `rbx oc universe migrate PLACE_ID... --preview`")
        })
        .collect::<Result<Vec<_>>>()?;
    anyhow::ensure!(
        !places.is_empty(),
        "Select places with `rbx oc universe migrate PLACE_ID... --preview`"
    );
    let inspect = || -> Result<Value> {
        let forecast=access.send(json!({"method":"GET","path":"/server-management/v1/universes/{universe}/restarts:forecast"}))?;
        Ok(migration_progress(&places, &forecast["body"]))
    };
    let mut status = inspect()?;
    if route.analysis.preview || status["complete"] == true {
        status["started"] = json!(false);
        return Ok(status);
    }
    anyhow::ensure!(
        status["remaining"]
            .as_object()
            .unwrap()
            .values()
            .all(|v| v["unavailable"] == false && v["servers"].is_number()),
        "Could not forecast every place. Check `rbx oc server forecast`"
    );
    anyhow::ensure!(
        route.wait_timeout.is_finite() && route.wait_timeout > 0.,
        "Use `--wait-timeout SECONDS`"
    );
    let history = || {
        access.send(
            json!({"method":"GET","path":"/server-management/v1/universes/{universe}/restarts"}),
        )
    };
    let before = route.wait.then(history).and_then(Result::ok);
    access.send(json!({"method":"POST","path":"/cloud/v2/universes/{universe}:restartServers","body":{"placeIds":places,"closeAllVersions":false,"bleedOffServers":false}}))?;
    if route.wait {
        let deadline = std::time::Instant::now()
            + std::time::Duration::from_secs_f64(route.wait_timeout.min(600.));
        while status["complete"] != true && std::time::Instant::now() < deadline {
            std::thread::sleep(
                std::time::Duration::from_secs(2)
                    .min(deadline.saturating_duration_since(std::time::Instant::now())),
            );
            status = inspect()
                .context("Migration requested. Run `rbx oc server forecast` to resume checking")?;
        }
        if let (Some(before), Ok(after)) = (before, history()) {
            status["failedVersions"] =
                json!(failed_migrations(&places, &before["body"], &after["body"]));
        } else {
            status["note"] = json!("Check failures with `rbx oc server restarts`");
        }
        if status["complete"] != true {
            status["next"] = json!("rbx oc server forecast");
        }
    }
    status["started"] = json!(true);
    Ok(status)
}

#[test]
fn running_servers_are_counted_by_version() {
    let server = |job: &str, version: &str, players: u64| json!({"jobId": job, "placeVersion": version, "occupancy": players});
    let body = json!({
        "gameServers": [server("a", "9", 1), server("b", "10", 2), server("c", "10", 4)],
        "totalCount": 300,
        "nextPageToken": "next",
        "more": true,
    });
    let mut seen = summarize(&body, Some(5));
    assert!(
        seen["note"]
            .take()
            .as_str()
            .unwrap()
            .contains("rbx oc place list")
    );
    assert_eq!(
        seen,
        json!({
            "placeId": 5, "players": 7, "servers": 300, "note": null,
            "versions": [
                {"version": 10, "players": 6, "servers": [{"jobId": "c", "players": 4}, {"jobId": "b", "players": 2}]},
                {"version": 9, "players": 1, "servers": [{"jobId": "a", "players": 1}]},
            ],
            "more": true, "nextPageToken": "next",
        })
    );
}

#[test]
fn log_coverage_and_partial_forecasts() {
    let mut groups = BTreeMap::new();
    for (version, job) in [(9, "a"), (9, "a"), (8, "b")] {
        group_logs(
            &mut groups,
            (version, job),
            &json!({"gameServerLogs":[{"message":"oops","severity":3}]}),
        );
    }
    let group = groups.values().next().unwrap();
    assert_eq!(group["count"], 3);
    assert_eq!(group["affectedJobs"], 2);
    assert_eq!(group["versions"], json!([9, 8]));
    let failed =
        json!({"placeRestartStatuses":{"10":{"state":"FAILED","filter":{"versions":[42]}}}});
    let past = json!({"restartStatuses":{"old":failed}});
    let now = json!({"restartStatuses":{"old":failed,"new":failed}});
    assert_eq!(failed_migrations(&[10], &past, &now).len(), 1);
    assert_eq!(
        failed_migrations(&[10], &past, &now)[0]["versions"],
        json!([42])
    );
    let forecast = json!({"placeForecasts":{"10":{"instancesImpacted":0}}});
    assert_eq!(migration_progress(&[10], &forecast)["complete"], true);
    assert_eq!(migration_progress(&[10, 11], &forecast)["complete"], false);
}

fn servers_request(version: impl ToString, filter: Option<&str>) -> Value {
    json!({
        "method": "GET",
        "path": LIST_PATH,
        "pathParams": { "version": version.to_string() },
        "query": { "Filter": filter },
    })
}

/// The version of the place a server runs.
fn place_version(server: &Value) -> u64 {
    let version = &server["placeVersion"];
    let number = version.as_str().and_then(|text| text.parse().ok());
    number.or_else(|| version.as_u64()).unwrap_or(0)
}

/// The running servers of a place, by the version they run on.
fn summarize(body: &Value, place: Option<i64>) -> Value {
    let servers = body["gameServers"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let players = |server: &Value| server["occupancy"].as_u64().unwrap_or(0);
    let mut versions = BTreeMap::<_, Vec<&Value>>::new();
    for server in servers {
        let version = Reverse(place_version(server));
        versions.entry(version).or_default().push(server);
    }
    let versions = versions.into_iter().map(|(Reverse(version), mut servers)| {
        servers.sort_by_key(|server| Reverse(players(server)));
        json!({
            "version": version,
            "players": servers.iter().map(|server| players(server)).sum::<u64>(),
            "servers": servers.into_iter().map(compact).collect::<Vec<_>>(),
        })
    });
    let mut result = json!({
        "placeId": place,
        "players": servers.iter().map(players).sum::<u64>(),
        "servers": body["totalCount"].as_u64().unwrap_or(servers.len() as u64),
        "versions": versions.collect::<Vec<_>>(),
        "note": "Only this place is counted; `rbx oc place list` names the others of the experience, --place-id ID picks one",
    });
    for key in ["more", "nextPageToken"] {
        if !body[key].is_null() {
            result[key] = body[key].clone();
        }
    }
    result
}

/// The server with a job ID. The list of all versions holds the running ones;
/// the logs of one that has ended name its version.
fn find(access: &Access, job: &str, active: bool) -> Result<Value> {
    let job = job.trim().to_ascii_lowercase();
    let filter = format!("jobId == {}", json!(job));
    let on = |version: &str| -> Result<Option<Value>> {
        let mut found = access.send(servers_request(version, Some(&filter)))?;
        Ok(found.pointer_mut("/body/gameServers/0").map(Value::take))
    };
    let mut server = on(ANY_VERSION)?;
    if server.is_none() && !active {
        let logs = access.send(json!({
            "method": "GET",
            "path": format!("{LIST_PATH}/{{job}}/logs"),
            "pathParams": { "version": ANY_VERSION, "job": job },
            "query": { "MaxPageSize": 1 },
        }))?;
        if let Some(version) = logs["body"]["gameServerLogs"][0]["placeVersion"].as_str() {
            server = on(version)?;
        }
    }
    let server = server.with_context(|| {
        format!(
            "No {} with job {job} in place {}. `rbx oc place list` names the experience's other places, --place-id ID searches one",
            if active { "running server" } else { "server" },
            access.identity.place_id.unwrap_or_default()
        )
    })?;
    Ok(json!({ "version": server["placeVersion"], "server": server }))
}

fn compact(server: &Value) -> Value {
    let mut entry = Map::new();
    for (from, to) in [
        ("jobId", "jobId"),
        ("occupancy", "players"),
        ("maxOccupancy", "maxPlayers"),
        ("type", "type"),
    ] {
        if let Some(value) = server.get(from) {
            entry.insert(to.to_string(), value.clone());
        }
    }
    if let Some(uptime) = server.get("uptime").and_then(Value::as_str) {
        entry.insert("uptime".to_string(), Value::String(whole_seconds(uptime)));
    }
    Value::Object(entry)
}

fn whole_seconds(uptime: &str) -> String {
    match uptime.rsplit_once(':') {
        Some((head, seconds)) => {
            format!("{head}:{}", seconds.split('.').next().unwrap_or(seconds))
        }
        None => uptime.to_string(),
    }
}

fn parse_severities(names: &[String]) -> Result<Vec<u64>> {
    let levels = names
        .iter()
        .map(|name| name.trim())
        .filter(|level| !level.is_empty())
        .map(|level| {
            let name = level.to_ascii_lowercase();
            let name = if name == "warn" { "warning" } else { &name };
            SEVERITIES
                .iter()
                .position(|known| *known == name)
                .or_else(|| {
                    level
                        .parse::<usize>()
                        .ok()
                        .filter(|index| *index < SEVERITIES.len())
                })
                .map(|index| index as u64)
                .with_context(|| {
                    format!("Unknown severity '{level}'; use error, warning, info or output")
                })
        })
        .collect::<Result<Vec<_>>>()?;
    if levels.is_empty() {
        bail!("--severity needs a level: error, warning, info or output");
    }
    Ok(levels)
}

fn filter_logs(body: &mut Value, grep: Option<&str>, severities: Option<&[u64]>) {
    let needle = grep.map(str::to_lowercase);
    let Some(entries) = body.get_mut("gameServerLogs").and_then(Value::as_array_mut) else {
        return;
    };
    let fetched = entries.len();
    for entry in entries.iter_mut() {
        if let Some(name) = entry
            .get("severity")
            .and_then(Value::as_u64)
            .and_then(|level| SEVERITIES.get(usize::try_from(level).ok()?))
        {
            entry["severityName"] = Value::String((*name).to_string());
        }
    }
    if needle.is_none() && severities.is_none() {
        return;
    }
    entries.retain(|entry| {
        let level = entry.get("severity").and_then(Value::as_u64);
        severities.is_none_or(|levels| level.is_some_and(|level| levels.contains(&level)))
            && needle.as_deref().is_none_or(|needle| {
                ["message", "stackTrace"].iter().any(|field| {
                    entry
                        .get(*field)
                        .and_then(Value::as_str)
                        .is_some_and(|text| text.to_lowercase().contains(needle))
                })
            })
    });
    body["fetched"] = json!(fetched);
}
