//! Open Cloud without an API key: Studio sends the request with what the user
//! allows an agent there for the open game.
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Result, anyhow};
use serde_json::{Map, Value, json};

use super::transport::API_ROOT;
use crate::automation::{Failure, studio_tool};
use crate::system::LockRecover;

const HOW_TO_ALLOW: &str = "in Studio, MCP at the bottom right, MCP Permissions; `rbx oc key add NAME` stores an API key instead";

/// The project whose Studio sends what has no key, set by `rbx oc` alone.
static OFFERED: Mutex<Option<Option<PathBuf>>> = Mutex::new(None);

pub(super) fn offer(project: Option<&Path>) {
    *OFFERED.lock_recover() = Some(project.map(Path::to_path_buf));
}

pub(super) fn offered() -> bool {
    OFFERED.lock_recover().is_some()
}

fn tool(name: &str, arguments: &Value) -> Result<Value> {
    let project = OFFERED.lock_recover().clone().flatten();
    studio_tool::run(project.as_deref(), name, arguments)
}

pub(super) fn refusal(status: u16) -> String {
    match status {
        401 => "Roblox takes only an API key for this; `rbx oc key add NAME` stores one".into(),
        _ => format!(
            "This is not allowed for the game. `rbx oc key` lists what is not, and the user allows it {HOW_TO_ALLOW}"
        ),
    }
}

/// Why there is no answer: without an API key the open Studio sends it.
pub(super) fn unsent(reason: &str) -> Failure {
    let message = format!(
        "There is no API key (`rbx oc key add NAME` stores one), and without one the open Studio sends the request: {reason}"
    );
    Failure::new("cloud_auth", message, false, "cloud")
}

/// `METHOD URL -> 200 OK`, a note of Studio, an empty line and the body.
fn parsed(text: &str) -> Option<(u16, &str, &str)> {
    let (head, body) = text.split_once("\n\n").unwrap_or((text, ""));
    let (_, status) = head.lines().next()?.rsplit_once(" -> ")?;
    let (code, reason) = status.split_once(' ').unwrap_or((status, ""));
    Some((code.parse().ok()?, reason, body))
}

/// The answer of an endpoint, or why Studio did not ask it, as a request sent
/// with a key gives them.
pub(super) fn send(
    method: &str,
    url: &str,
    body: Option<&Value>,
    form: Option<[&Map<String, Value>; 2]>,
    files: &Map<String, Value>,
) -> Result<ureq::Response, Failure> {
    let endpoint = url.strip_prefix(API_ROOT).unwrap_or(url);
    let mut arguments = json!({ "method": method, "endpoint": endpoint });
    if let Some(body) = body {
        arguments["body"] = json!(body.to_string());
    }
    if let Some(fields) = form {
        let fields = fields.into_iter().flatten();
        let fields = fields.map(|(name, value)| (name.clone(), value.clone()));
        arguments["body"] = json!(Value::Object(fields.collect()).to_string());
        arguments["bodyEncoding"] = json!("multipart");
        let paths = files.iter().flat_map(|(name, paths)| {
            let paths = match paths {
                Value::Array(paths) => paths.clone(),
                path => vec![path.clone()],
            };
            paths.into_iter().map(move |path| {
                let path = path.as_str().map(std::path::absolute);
                json!({ "name": name, "path": path.and_then(Result::ok) })
            })
        });
        let paths = paths.collect::<Vec<_>>();
        if !paths.is_empty() {
            arguments["files"] = json!(paths);
        }
    }
    let text = match tool("open_cloud_invoke", &arguments) {
        Ok(answer) => match (answer["text"].as_str(), &answer["result"]) {
            (Some(text), _) => text.to_string(),
            (None, result) => result.to_string(),
        },
        // An answer other than 200 is an error of the tool.
        Err(error) => format!("{error:#}"),
    };
    match parsed(&text) {
        Some((status, reason, body)) => {
            ureq::Response::new(status, reason, body).map_err(|error| unsent(&error.to_string()))
        }
        None if text.contains("has not been granted") => {
            Err(Failure::new("cloud_auth", refusal(403), false, "cloud"))
        }
        None => Err(unsent(&text)),
    }
}

/// What the user allows an agent for the game `universe`, or for the open one.
pub(super) fn permissions(universe: Option<i64>) -> Result<Value> {
    let game = match universe {
        Some(universe) => json!({ "experience_id": universe }),
        None => json!({}),
    };
    let answer = tool("get_permissions", &game).map_err(|error| {
        let told = format!("{error:#}");
        anyhow!(told.replace(
            "pass the experience_id of another experience",
            "name another game with `--universe ID`"
        ))
    })?;
    let game = &answer["result"]["experience"];
    let game = if game.is_object() {
        game
    } else {
        &answer["result"]
    };
    let listed = |allowed: bool| {
        let all = game["permissions"].as_array().into_iter().flatten();
        let these = all.filter(|one| (one["allowed"] == true) == allowed);
        these
            .filter_map(|one| one["name"].as_str())
            .collect::<Vec<_>>()
    };
    Ok(json!({
        "credential": "none; Studio sends requests with what the user allows for this game",
        "preset": game["preset"],
        "allowed": listed(true).len(),
        "notAllowed": listed(false),
        "toAllow": format!("The user does it {HOW_TO_ALLOW}"),
    }))
}

#[test]
fn studios_answer_is_read_as_the_endpoints_own() {
    let answer =
        "PATCH https://apis.roblox.com/x -> 403 Forbidden\nThe token lacks it.\n\n{\"errors\":[]}";
    assert_eq!(parsed(answer), Some((403, "Forbidden", "{\"errors\":[]}")));
    let empty = "DELETE https://apis.roblox.com/x -> 204 No Content";
    assert_eq!(parsed(empty), Some((204, "No Content", "")));
    assert_eq!(parsed("Could not acquire an access token"), None);
}
