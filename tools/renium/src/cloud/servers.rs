//! Live game servers: the newest versions' servers at a glance, a job found by
//! its ID, and filters for server logs.
use std::cmp::Reverse;

use anyhow::{Context, Result, bail};
use clap::Args;
use serde_json::{Map, Value, json};

use super::discovery::place_history;
use super::paging::{MAX_PAGES, PAGE_SIZE, Pager, Plan};
use super::routes::{Access, RouteArgs, resolve_action, write_output};
use super::transport::placeholder_hint;

const RECENT_VERSIONS: usize = 10;
const VERSION_PAGES: usize = 10;
const OPTIONS_PATH: &str =
    "/server-management/v1/universes/{universe}/places/{place}/game-servers:filter-options";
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
    if args.active && !matches!(action, "list" | "find" | "logs") {
        bail!("--active works with list, find and logs");
    }
    if (args.grep.is_some() || !args.severity.is_empty()) && action != "logs" {
        bail!("--grep and --severity work with logs");
    }
    let scans = action == "find" || (action == "list" && args.route.values.is_empty());
    if scans && (args.route.limit.is_some() || args.route.cursor.is_some()) {
        bail!(
            "-l and --cursor need a VERSION (rbx oc server list VERSION); without one, --pages N sets how many pages of 100 servers are read per version"
        );
    }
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
        route,
        active,
        grep,
        ..
    } = args;
    let pages = match route.pages {
        Some(pages) => pages.get(),
        None if route.all => MAX_PAGES,
        None => VERSION_PAGES,
    };
    let result = match action {
        "list" if route.values.is_empty() => recent(access, pages)?,
        "find" => find(access, &route.values[0], active, pages)?,
        "logs" if route.values.len() != 2 || active => server_logs(
            access,
            &route,
            active,
            pages,
            grep.as_deref(),
            severities.as_deref(),
        )?,
        "logs" => {
            return super::routes::run("server", access, route, |body| {
                filter_logs(body, grep.as_deref(), severities.as_deref());
            });
        }
        "list" => {
            return super::routes::run("server", access, route, |body| {
                if active {
                    keep_active(body);
                }
            });
        }
        _ => return super::routes::run("server", access, route, |_| {}),
    };
    match route.output {
        Some(path) => write_output(&path, &result, false),
        None => Ok(result),
    }
}

fn server_logs(
    access: &Access,
    route: &RouteArgs,
    active: bool,
    pages: usize,
    grep: Option<&str>,
    severities: Option<&[u64]>,
) -> Result<Value> {
    let version = route
        .values
        .first()
        .context("Use `rbx oc server logs VERSION [JOB...] --active`")?;
    let mut jobs = route.values[1..].to_vec();
    let mut more = false;
    let version_number: u64 = version
        .parse()
        .ok()
        .context("Expected: rbx oc server logs VERSION [JOB...] (VERSION is the place version number; `rbx oc server list` shows it)")?;
    if jobs.is_empty() || active {
        let live = scan(access, version_number, pages, |_| false)?;
        more = live.more;
        let wanted = jobs;
        jobs = live
            .servers
            .iter()
            .filter(|s| !active || is_active(s))
            .filter_map(|s| s["jobId"].as_str())
            .filter(|id| wanted.is_empty() || wanted.iter().any(|w| w == id))
            .map(str::to_string)
            .collect();
    }
    jobs.sort();
    jobs.dedup();
    let found = jobs.len();
    jobs.truncate(128);
    let mut groups = std::collections::BTreeMap::new();
    let mut unavailable = Map::new();
    let mut truncated = Vec::new();
    let fetch = |job: &String| {
        let mut single = route.clone();
        single.output = None;
        single.values = vec![version.clone(), job.clone()];
        super::routes::run("server", access, single, |body| {
            filter_logs(body, grep, severities)
        })
    };
    for (job, response) in super::read_many(&jobs, fetch) {
        match response {
            Ok(body) => {
                if body["more"] == true
                    || body["nextPageToken"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
                {
                    truncated.push(job);
                }
                group_logs(&mut groups, job, &body);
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
    Ok(
        json!({"version":version,"found":found,"read":jobs.len()-unavailable.len(),"jobsTruncated":more||found>jobs.len(),"logsTruncated":truncated,"unavailable":unavailable,"groups":groups.into_values().collect::<Vec<_>>()}),
    )
}

fn group_logs(
    groups: &mut std::collections::BTreeMap<(String, String), Value>,
    job: &str,
    body: &Value,
) {
    for entry in body["gameServerLogs"].as_array().into_iter().flatten() {
        let key = (entry["severity"].to_string(), entry["message"].to_string());
        let group = groups
            .entry(key)
            .or_insert_with(|| json!({"example":entry,"count":0,"jobs":[]}));
        group["count"] = json!(group["count"].as_u64().unwrap_or(0) + 1);
        let jobs = group["jobs"].as_array_mut().unwrap();
        if jobs.last().is_none_or(|last| last != job) {
            jobs.push(json!(job));
        }
        group["affectedJobs"] = json!(jobs.len());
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
fn log_coverage_and_partial_forecasts() {
    let mut groups = std::collections::BTreeMap::new();
    for job in ["a", "a", "b"] {
        group_logs(
            &mut groups,
            job,
            &json!({"gameServerLogs":[{"message":"oops","severity":3}]}),
        );
    }
    let group = groups.values().next().unwrap();
    assert_eq!(group["count"], 3);
    assert_eq!(group["affectedJobs"], 2);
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

/// Versions to look at, newest first, and whether each is known to have
/// servers (true when the filter options listed them).
fn versions(access: &Access) -> Result<(Vec<u64>, bool)> {
    if access.identity.game_id.is_none() {
        bail!(
            "Listing servers needs {{universe}}: {}",
            placeholder_hint("universe")
        );
    }
    let place = access.identity.place_id.with_context(|| {
        format!(
            "Listing servers needs {{place}}: {}",
            placeholder_hint("place")
        )
    })?;
    let options = access.send(json!({ "method": "GET", "path": OPTIONS_PATH }));
    if let Ok(response) = &options {
        let versions = place_versions(&response["body"]);
        if !versions.is_empty() {
            return Ok((versions, true));
        }
    }
    let published = place_history(
        |request| access.send(request).ok(),
        place,
        |versions| versions.iter().filter(|version| version.published).count() >= RECENT_VERSIONS,
    )
    .into_iter()
    .flatten()
    .filter(|version| version.published)
    .map(|version| version.number)
    .collect::<Vec<_>>();
    match options {
        Err(error) if published.is_empty() => Err(error),
        _ => Ok((published, false)),
    }
}

fn place_versions(options: &Value) -> Vec<u64> {
    let mut versions = options
        .pointer("/filters/PlaceVersion/values")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_u64().or_else(|| value.as_str()?.parse().ok()))
        .collect::<Vec<_>>();
    versions.sort_unstable_by_key(|version| Reverse(*version));
    versions.dedup();
    versions
}

struct Scan {
    servers: Vec<Value>,
    more: bool,
}

fn scan(
    access: &Access,
    version: u64,
    pages: usize,
    until: impl Fn(&Value) -> bool,
) -> Result<Scan> {
    let pager = Pager {
        size: "MaxPageSize",
        token: "PageToken",
        plan: Plan { limit: None, pages },
    };
    let mut collected = pager.collect(
        json!({
            "method": "GET",
            "path": LIST_PATH,
            "pathParams": { "version": version },
            "query": { "MaxPageSize": PAGE_SIZE },
        }),
        |request| Ok(access.send(request.clone())?["body"].take()),
        until,
    )?;
    let servers = match collected.body["gameServers"].take() {
        Value::Array(servers) => servers,
        _ => Vec::new(),
    };
    Ok(Scan {
        servers,
        more: collected.more,
    })
}

fn recent(access: &Access, pages: usize) -> Result<Value> {
    let (versions, listed) = versions(access)?;
    let (scanned, older) = versions.split_at(versions.len().min(RECENT_VERSIONS));
    let mut scans = super::read_many(scanned, |&version| scan(access, version, pages, |_| false))
        .map(|(&version, result)| (version, result))
        .collect::<Vec<_>>();
    if scans.iter().all(|(_, scan)| scan.is_err())
        && let Some((_, Err(error))) = scans.pop()
    {
        return Err(error);
    }
    Ok(summarize(scans, if listed { older } else { &[] }))
}

fn summarize(scans: Vec<(u64, Result<Scan>)>, older: &[u64]) -> Value {
    let mut players = 0;
    let mut servers = 0;
    let mut versions = Vec::new();
    for (version, scan) in scans {
        let scan = match scan {
            Ok(scan) => scan,
            Err(error) => {
                versions.push(json!({ "version": version, "error": format!("{error:#}") }));
                continue;
            }
        };
        if scan.servers.is_empty() {
            continue;
        }
        let (active, ended): (Vec<&Value>, Vec<&Value>) =
            scan.servers.iter().partition(|server| is_active(server));
        let mut listed = active.into_iter().map(compact).collect::<Vec<_>>();
        listed.sort_by_key(|server| Reverse(server["players"].as_u64().unwrap_or(0)));
        let version_players = listed
            .iter()
            .filter_map(|server| server["players"].as_u64())
            .sum::<u64>();
        players += version_players;
        servers += listed.len();
        let mut entry = json!({
            "version": version,
            "players": version_players,
            "servers": listed,
            "ended": ended.len(),
        });
        if scan.more {
            entry["more"] = Value::Bool(true);
        }
        versions.push(entry);
    }
    let mut result = json!({ "players": players, "servers": servers, "versions": versions });
    if !older.is_empty() {
        result["olderVersions"] = json!(older);
    }
    result
}

fn find(access: &Access, job: &str, active: bool, pages: usize) -> Result<Value> {
    let job = job.trim();
    let matches = |server: &Value| {
        server
            .get("jobId")
            .and_then(Value::as_str)
            .is_some_and(|id| id.eq_ignore_ascii_case(job))
            && (!active || is_active(server))
    };
    let (versions, _) = versions(access)?;
    let scanned = &versions[..versions.len().min(RECENT_VERSIONS)];
    for &version in scanned {
        let scan = scan(access, version, pages, |page| {
            page.get("gameServers")
                .and_then(Value::as_array)
                .is_some_and(|servers| servers.iter().any(matches))
        })?;
        if let Some(server) = scan.servers.into_iter().find(|server| matches(server)) {
            return Ok(json!({ "version": version, "server": server }));
        }
    }
    bail!(
        "No {}server with job {job} in versions {}; pass --pages N to read more of each version, or `rbx oc server list VERSION`",
        if active { "active " } else { "" },
        scanned
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn is_active(server: &Value) -> bool {
    server.get("shutDown").and_then(Value::as_bool) != Some(true)
        && server
            .get("status")
            .and_then(Value::as_str)
            .is_none_or(|status| status.eq_ignore_ascii_case("active"))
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

fn keep_active(body: &mut Value) {
    if let Some(servers) = body.get_mut("gameServers").and_then(Value::as_array_mut) {
        servers.retain(is_active);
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
