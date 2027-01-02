use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::{BoundContext, Failure, State, StudioReopenTarget};
pub(crate) use crate::app::context::Selection;
#[cfg(not(windows))]
use crate::editor::review::local_place_path_for_pid;
#[cfg(windows)]
use crate::editor::review::local_place_path_from_studio_title;
use crate::project::experience::{
    AmbiguousExperiencePlace, ExperiencePlace, find_experience_root, resolve_experience_place,
};
use crate::project::{config, workflows};
use crate::studio::bridge::{BRIDGE_ROLE_EDIT, BridgeInfoPayload, BridgeServer, BridgeTarget};
use crate::studio::target::place_matches;
use crate::system::LockRecover;
use crate::system::files::{canonical_path, hex};

fn object(value: &Value) -> std::result::Result<&Map<String, Value>, Failure> {
    value
        .as_object()
        .ok_or_else(|| Failure::new("bad_req", "p must be an object", false, "context"))
}

fn string(object: &Map<String, Value>, key: &str) -> Option<String> {
    object.get(key).and_then(|value| match value {
        Value::String(value) => Some(value.clone()),
        Value::Number(value) => Some(value.to_string()),
        _ => None,
    })
}

fn fingerprint(project: &Path, experience: &Path) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(project.as_os_str().to_string_lossy().as_bytes());
    if project.is_file() {
        let identity = config::identity_of(project)
            .with_context(|| format!("Failed to read {}", project.display()))?;
        hash.update(identity);
    } else {
        hash.update(b"missing-project");
    }
    let manifest = experience.join("renium.experience.json");
    if manifest.is_file() {
        hash.update(
            fs::read(&manifest)
                .with_context(|| format!("Failed to read {}", manifest.display()))?,
        );
    }
    Ok(hex(&hash.finalize()))
}

fn bind_project_failure(error: anyhow::Error) -> Failure {
    let code = if error.downcast_ref::<AmbiguousExperiencePlace>().is_some() {
        "ambiguous_place"
    } else {
        "no_project"
    };
    Failure::new(code, format!("{error:#}"), false, "bind")
}

fn ambiguous_studios(candidates: &[Value]) -> Failure {
    let compact = candidates
        .iter()
        .map(|entry| {
            json!({
                "id": entry.get("runtimeId"),
                "n": entry.get("studioName").or_else(|| entry.get("placeName")),
                "p": entry.get("placeId"),
            })
        })
        .collect::<Vec<_>>();
    let names = candidates
        .iter()
        .map(|entry| {
            let name = entry
                .get("studioName")
                .or_else(|| entry.get("placeName"))
                .and_then(Value::as_str)
                .unwrap_or("?");
            match entry.get("placeId").and_then(Value::as_i64) {
                Some(place) if place > 0 => format!("{name} ({place})"),
                _ => name.to_string(),
            }
        })
        .collect::<Vec<_>>();
    let choose = if names.windows(2).all(|pair| pair[0] == pair[1]) {
        "`rbx so <file|placeId>` takes one of them for the commands that follow"
    } else {
        "Pass --place <placeId|window name> before the command (or set RENIUM_PLACE); --runtime-id does not choose"
    };
    let names = names.join(", ");
    Failure::new(
        "ambiguous_place",
        format!("More than one Studio runtime matches this project: {names}. {choose}"),
        false,
        "studios",
    )
    .detail(json!({ "candidates": compact }))
}

fn client_matches(entry: &Value, selector: &str) -> bool {
    if selector.trim().is_empty() {
        return true;
    }
    place_matches(
        &BridgeInfoPayload {
            runtime_id: entry
                .get("runtimeId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            place_id: entry.get("placeId").and_then(Value::as_i64),
            game_id: entry.get("gameId").and_then(Value::as_i64),
            ..BridgeInfoPayload::default()
        },
        selector,
    )
}

fn client_selector(entry: &Value) -> Option<String> {
    let place_id = entry
        .get("placeId")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)?;
    Some(
        entry
            .get("gameId")
            .and_then(Value::as_i64)
            .filter(|id| *id > 0)
            .map_or_else(
                || place_id.to_string(),
                |game_id| format!("{game_id}:{place_id}"),
            ),
    )
}

fn runtime_selector(
    requested: Option<&str>,
    identity: Option<&ExperiencePlace>,
    saved_target: Option<&StudioReopenTarget>,
) -> String {
    // Manifest aliases/names select a project, not Studio's mutable display name.
    if let Some(requested) = requested
        && !identity.is_some_and(|place| place.matches_selector(requested))
    {
        return requested.to_string();
    }
    let place_id = identity
        .and_then(|place| place.place_id)
        .filter(|id| *id > 0);
    let game_id = identity
        .and_then(|place| place.game_id)
        .filter(|id| *id > 0);
    match (game_id, place_id) {
        (Some(game_id), Some(place_id)) => format!("{game_id}:{place_id}"),
        (_, Some(place_id)) => place_id.to_string(),
        _ => saved_target
            .and_then(|target| {
                match (
                    target.game_id.filter(|id| *id > 0),
                    target.place_id.filter(|id| *id > 0),
                ) {
                    (Some(game_id), Some(place_id)) => Some(format!("{game_id}:{place_id}")),
                    (_, Some(place_id)) => Some(place_id.to_string()),
                    _ => target.file.as_ref().map(|file| file.display().to_string()),
                }
            })
            .or_else(|| requested.map(str::to_string))
            .or_else(|| identity.map(|place| place.alias.clone()))
            .unwrap_or_default(),
    }
}

fn client_matches_saved_target(
    bridge: &BridgeServer,
    entry: &Value,
    target: &StudioReopenTarget,
    known: bool,
) -> bool {
    if let Some(place_id) = target.place_id.filter(|id| *id > 0) {
        return entry.get("placeId").and_then(Value::as_i64) == Some(place_id)
            && target.game_id.filter(|id| *id > 0).is_none_or(|game_id| {
                entry.get("gameId").and_then(Value::as_i64) == Some(game_id)
            });
    }
    let Some(expected_file) = target.file.as_deref() else {
        return false;
    };
    client_local_file(bridge, entry, known).is_some_and(|file| {
        canonical_path(&file).unwrap_or(file)
            == canonical_path(expected_file).unwrap_or_else(|_| expected_file.to_path_buf())
    })
}

pub(super) fn client_local_file(
    bridge: &BridgeServer,
    entry: &Value,
    known: bool,
) -> Option<PathBuf> {
    let pid = studio_of(bridge, entry)?;
    let session = session_of(entry);
    let shown = known_window(pid, &session, known).or_else(|| look_at_window(pid, session).ok());
    shown?.file
}

fn studio_of(bridge: &BridgeServer, entry: &Value) -> Option<u32> {
    let runtime = entry["runtimeId"].as_str()?;
    bridge
        .studio_pid_for_runtime(BridgeTarget::Edit, runtime)
        .ok()
}

/// What the window of a Studio showed when Studio last told.
#[derive(Clone)]
struct ShownWindow {
    session: String,
    #[cfg(not(target_os = "linux"))]
    title: String,
    file: Option<PathBuf>,
    asked: Instant,
}

/// By process. A look takes 2 to 200 ms, and a command looks at every Studio
/// that is open.
static SHOWN: Mutex<BTreeMap<u32, ShownWindow>> = Mutex::new(BTreeMap::new());

/// The time in which the questions of one command get one answer.
const ONE_LOOK: Duration = Duration::from_millis(250);

/// What stays the same while a Studio has one place open under one name: its
/// plugin connects anew with every place, and tells when the place is renamed.
fn session_of(client: &Value) -> String {
    let told = ["runtimeId", "placeId", "placeName"].map(|key| &client[key]);
    json!(told).to_string()
}

/// What the window of Studio `pid` is known to show in this `session`, where
/// that will do. Studio is asked again meanwhile, so that the next command
/// knows what changed.
fn known_window(pid: u32, session: &str, will_do: bool) -> Option<ShownWindow> {
    let mut shown = SHOWN.lock_recover();
    // All of them together are asked no more often than one alone.
    let one_look = ONE_LOOK * shown.len() as u32;
    let known = (shown.get_mut(&pid)).filter(|known| will_do && known.session == session)?;
    if known.asked.elapsed() > one_look {
        known.asked = Instant::now();
        let session = known.session.clone();
        std::thread::spawn(move || look_at_window(pid, session));
    }
    Some(known.clone())
}

/// What the window of Studio `pid` shows now, for the next commands to know.
fn look_at_window(pid: u32, session: String) -> Result<ShownWindow> {
    #[cfg(not(target_os = "linux"))]
    let title = crate::studio::input::studio_window_title(pid)?;
    let window = ShownWindow {
        session,
        #[cfg(windows)]
        file: local_place_path_from_studio_title(&title),
        #[cfg(not(windows))]
        file: local_place_path_for_pid(pid),
        #[cfg(not(target_os = "linux"))]
        title,
        asked: Instant::now(),
    };
    let mut shown = SHOWN.lock_recover();
    shown.retain(|pid, _| crate::daemon::is_process_alive(*pid));
    shown.insert(pid, window.clone());
    Ok(window)
}

/// The Studios `select` finds by what their windows are known to show, or by
/// what they show now unless that singles one out that still shows it.
fn by_known_windows(
    bridge: Option<&BridgeServer>,
    select: impl Fn(bool) -> std::result::Result<Vec<Value>, Failure>,
) -> std::result::Result<Vec<Value>, Failure> {
    let known = select(true)?;
    let holds = match &known[..] {
        [studio] => bridge.is_none_or(|bridge| shows_the_same(bridge, studio)),
        _ => SHOWN.lock_recover().is_empty(),
    };
    if holds {
        return Ok(known);
    }
    select(false)
}

/// Whether a Studio still has the file open that it is known to show: nothing
/// tells of one saved in another folder under the same name.
#[cfg(not(target_os = "macos"))]
fn shows_the_same(bridge: &BridgeServer, studio: &Value) -> bool {
    let file = |known| client_local_file(bridge, studio, known);
    file(true) == file(false)
}

/// As on the other systems, but a window takes up to 200 ms to tell on macOS,
/// and the locks a Studio holds beside its places take none.
#[cfg(target_os = "macos")]
fn shows_the_same(bridge: &BridgeServer, studio: &Value) -> bool {
    let known = client_local_file(bridge, studio, true);
    let pid = studio_of(bridge, studio);
    known
        .zip(pid)
        .is_none_or(|(known, pid)| has_locked(pid, &known))
}

/// Whether process `pid` holds the lock beside `place`, or none beside any.
#[cfg(target_os = "macos")]
fn has_locked(pid: u32, place: &Path) -> bool {
    let mut locked = crate::daemon::transport::files_held_by(pid);
    locked.retain_mut(|file| {
        let place = crate::studio::target::place_of_lock(file);
        place.map(|place| *file = place).is_some()
    });
    let real = |file: &Path| canonical_path(file).unwrap_or_else(|_| file.to_path_buf());
    locked.is_empty() || locked.iter().any(|file| real(file) == real(place))
}

/// Keeps the Studios on a place of this project. Without one, those on a place
/// of the same project in another worktree; without these, all others. When
/// nothing names a place, the Studios of other projects drop out; a named
/// place keeps them, since the name may mean one of them.
fn prefer_project_local_file(
    candidates: Vec<Value>,
    root: &Path,
    drop_foreign: bool,
    mut local_file: impl FnMut(&Value) -> Option<PathBuf>,
) -> Vec<Value> {
    // Both sides canonical: on macOS a document path can resolve through the
    // data volume (/System/Volumes/Data/Users/...) while the root does not.
    let root = canonical_path(root).unwrap_or_else(|_| root.to_path_buf());
    let [mut own, mut of_worktrees, mut others] = [const { Vec::new() }; 3];
    for entry in candidates {
        match workflows::project_of(local_file(&entry).as_deref(), &entry) {
            Some(project) if project == root => own.push(entry),
            Some(project) if !workflows::is_another_project(&project, &root) => {
                of_worktrees.push(entry);
            }
            Some(_) if drop_foreign => {}
            _ => others.push(entry),
        }
    }
    [own, of_worktrees, others]
        .into_iter()
        .find(|found| !found.is_empty())
        .unwrap_or_default()
}

/// Drops the other Studios on the place that the project opened, as long as the
/// one that it opened there has it open: a person can open the place as well.
fn stay_in_opened_studio(
    bridge: &BridgeServer,
    root: &Path,
    candidates: &mut Vec<Value>,
    known: bool,
) {
    let Some((place, pid)) = super::opened_studio(root).filter(|_| !candidates.is_empty()) else {
        return;
    };
    let is_another = |entry: &Value| {
        entry["pid"]
            .as_u64()
            .is_some_and(|other| other != u64::from(pid))
            && client_matches_saved_target(bridge, entry, &place, known)
    };
    if candidates.iter().any(is_another)
        && (candidates.iter().any(|entry| entry["pid"] == pid)
            || workflows::place_windows(
                Some(&place),
                root,
                "",
                &bridge.list_bridge_clients(),
                &workflows::studio_windows(),
            )
            .0
            .contains(&pid))
    {
        candidates.retain(|entry| !is_another(entry));
    }
}

pub(super) fn studio_candidates_from(clients: &[Value], selector: &str) -> Vec<Value> {
    let mut seen = HashSet::new();
    clients
        .iter()
        .filter(|entry| entry.get("role").and_then(Value::as_str) == Some(BRIDGE_ROLE_EDIT))
        .filter(|entry| client_matches(entry, selector))
        .filter(|entry| {
            let id = entry
                .get("runtimeId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            !id.is_empty() && seen.insert(id.to_string())
        })
        .cloned()
        .collect()
}

fn studio_candidates(
    bridge: &BridgeServer,
    selector: &str,
    known: bool,
) -> std::result::Result<Vec<Value>, Failure> {
    let clients = bridge.edit_clients();
    #[cfg(not(target_os = "linux"))]
    {
        let mut titles = std::collections::HashMap::new();
        studio_candidates_with_current_titles(
            &clients,
            selector,
            |runtime, again| {
                let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, runtime)?;
                // A just-closed runtime can remain in the socket inventory until
                // its reader observes EOF. It no longer has a window to inspect.
                if !crate::daemon::is_process_alive(pid) {
                    return Ok(None);
                }
                if let Some(title) = titles.get(&pid) {
                    return Ok(Some(String::clone(title)));
                }
                let session = (clients.iter())
                    .find(|client| client["runtimeId"] == runtime)
                    .map(session_of)
                    .unwrap_or_default();
                if let Some(shown) = known_window(pid, &session, known) {
                    return Ok(Some(shown.title));
                }
                // One without a window that another home folder's Renium opened.
                if crate::studio::input::process_executable_path(pid).is_ok_and(|program| {
                    crate::studio::headless::is_foreign(&program.to_string_lossy(), pid)
                }) {
                    return Ok(None);
                }
                let shown = match again {
                    false => look_at_window(pid, session),
                    true => look_with_retries(pid, &session, || bridge.check_answers(runtime)),
                };
                // The process can exit during the accessibility query too.
                if shown.is_err() && !crate::daemon::is_process_alive(pid) {
                    return Ok(None);
                }
                let title = shown?.title;
                titles.insert(pid, title.clone());
                Ok(Some(title))
            },
            || bridge.edit_clients(),
        )
    }
    #[cfg(target_os = "linux")]
    Ok(studio_candidates_with_titles(
        &clients,
        selector,
        |runtime| {
            let entry = clients.iter().find(|entry| entry["runtimeId"] == runtime)?;
            let name = match client_local_file(bridge, entry, known) {
                Some(file) => file.display().to_string(),
                None => entry["placeName"].as_str()?.to_string(),
            };
            Some(format!("{name} - Roblox Studio"))
        },
    ))
}

/// A Studio busy with a heavy batch can refuse an accessibility query for a
/// moment; one such refusal must not fail the selection of another place, so
/// the read is retried briefly before it counts as unavailable. One that does
/// not answer its plugin's channel either hangs, and that is what is told.
#[cfg(not(target_os = "linux"))]
fn look_with_retries(
    pid: u32,
    session: &str,
    check_answers: impl Fn() -> Result<()>,
) -> Result<ShownWindow> {
    let mut attempt = 0;
    loop {
        let error = match look_at_window(pid, session.to_owned()) {
            Ok(shown) => return Ok(shown),
            Err(error) => error,
        };
        attempt += 1;
        if attempt == 4 || !crate::daemon::is_process_alive(pid) {
            return Err(error.context(format!("Could not read Studio {pid}'s window name")));
        }
        check_answers()?;
        std::thread::sleep(std::time::Duration::from_millis(150 * attempt));
    }
}

/// Whether a Studio that shows no name can have the place open that `selector`
/// names. Its plugin tells the name of an open file, but not always the one of a
/// published place, which then counts unless another Studio shows it.
#[cfg(any(not(target_os = "linux"), test))]
fn could_show(client: &Value, selector: &str, shown: bool) -> bool {
    let name = |text: &str| {
        let file = text.trim().rsplit(['/', '\\']).next().unwrap_or_default();
        let file = file.trim_end_matches('*').to_lowercase();
        file.trim_end_matches(".rbxlx")
            .trim_end_matches(".rbxl")
            .to_owned()
    };
    let told = client["placeName"].as_str().map(name).unwrap_or_default();
    told.is_empty()
        || told.contains(&name(selector))
        || !shown && !crate::studio::target::names_place_file(selector)
}

/// `window_title` is asked once for each Studio, and once more with patience
/// where one that did not tell can be the wanted one.
#[cfg(any(not(target_os = "linux"), test))]
fn studio_candidates_with_current_titles(
    clients: &[Value],
    selector: &str,
    mut window_title: impl FnMut(&str, bool) -> Result<Option<String>>,
    current_clients: impl Fn() -> Vec<Value>,
) -> std::result::Result<Vec<Value>, Failure> {
    let mut look = |again| {
        let mut failures = Vec::new();
        let mut inspected = false;
        let mut candidates = studio_candidates_with_titles(clients, selector, |runtime| {
            inspected = true;
            match window_title(runtime, again) {
                Ok(title) => title,
                Err(error) => {
                    failures.push((runtime.to_string(), error));
                    None
                }
            }
        });
        if !inspected {
            return (candidates, None);
        }
        // A different place can close while its title is being inspected. Only
        // current runtimes can contribute either a match or a lookup failure.
        let current = studio_candidates_from(&current_clients(), "");
        let find = |id: &str| current.iter().find(|entry| entry["runtimeId"] == id);
        candidates.retain(|entry| {
            entry["runtimeId"]
                .as_str()
                .is_some_and(|id| find(id).is_some())
        });
        let failed = failures.into_iter().find(|(id, _)| {
            find(id).is_some_and(|client| could_show(client, selector, !candidates.is_empty()))
        });
        (candidates, failed.map(|(_, error)| error))
    };
    let mut looked = look(false);
    if looked.1.is_some() {
        looked = look(true);
    }
    let (candidates, failed) = looked;
    if let Some(error) = failed {
        if crate::studio::bridge::is_response_timeout(&error) {
            return Err(Failure::new("timeout", error.to_string(), true, "studios"));
        }
        return Err(Failure::new(
            "studio_name_unavailable",
            format!(
                "{error:#}. Use a place ID or configured alias if window-name access is unavailable"
            ),
            false,
            "studios",
        ));
    }
    Ok(candidates)
}

fn studio_candidates_with_titles(
    clients: &[Value],
    selector: &str,
    mut window_title: impl FnMut(&str) -> Option<String>,
) -> Vec<Value> {
    let requested = selector.trim();
    if requested.is_empty()
        || requested.parse::<i64>().is_ok()
        || requested.split_once(':').is_some_and(|(game, place)| {
            game.parse::<i64>().is_ok() && place.parse::<i64>().is_ok()
        })
    {
        return studio_candidates_from(clients, selector);
    }
    // A published document can be called DTE while game.Name is still Place1.
    // Only inspect the OS-verified owner of a connected Edit runtime; never
    // use focus or choose one of several matching documents.
    let mut candidates = Vec::new();
    for mut entry in studio_candidates_from(clients, "") {
        let Some(title) = entry["runtimeId"].as_str().and_then(&mut window_title) else {
            continue;
        };
        let documents = studio_title_documents(&title);
        let matches = |name: &str| {
            let info = BridgeInfoPayload {
                place_name: name.to_string(),
                ..Default::default()
            };
            place_matches(&info, selector)
        };
        let matched = documents
            .iter()
            .find(|name| name.eq_ignore_ascii_case(selector.trim()))
            .or_else(|| documents.iter().find(|name| matches(name)))
            .copied();
        if let Some(name) = matched {
            entry["studioName"] = json!(name);
            candidates.push(entry);
        }
    }
    candidates
}

/// The document names a Studio window title can stand for. The title is
/// "<document> - Roblox Studio"; an open script tab appends " - <Script>" to
/// the document, so the whole remainder comes first and every shorter prefix
/// at a " - " boundary follows.
pub(crate) fn studio_title_documents(title: &str) -> Vec<&str> {
    let Some(value) = title.strip_suffix(" - Roblox Studio") else {
        return Vec::new();
    };
    let value = value.trim();
    if value.is_empty() {
        return Vec::new();
    }
    let mut candidates = vec![value];
    let mut end = value.len();
    while let Some(index) = value[..end].rfind(" - ") {
        end = index;
        let prefix = value[..end].trim_end();
        if !prefix.is_empty() {
            candidates.push(prefix);
        }
    }
    candidates
}

pub(super) fn context_clients(clients: Vec<Value>, context: &BoundContext) -> Vec<Value> {
    clients
        .into_iter()
        .filter(|entry| {
            context.runtime_id.as_deref().map_or_else(
                || client_matches(entry, &context.selector),
                |runtime_id| {
                    entry.get("runtimeId").and_then(Value::as_str) == Some(runtime_id)
                        || entry.get("launchEditRuntimeId").and_then(Value::as_str)
                            == Some(runtime_id)
                },
            )
        })
        .collect()
}

fn bootstrap(state: &State, root: &Path) -> std::result::Result<Value, Failure> {
    let project_root = canonical_path(root)
        .map_err(|error| Failure::new("no_project", format!("{error:#}"), false, "project-init"))?;
    if !project_root.is_dir() {
        return Err(Failure::new(
            "no_project",
            "Bootstrap root must be an existing directory",
            false,
            "project-init",
        ));
    }
    let project_path = project_root.join(config::PROJECT_FILE_NAME);
    let fingerprint = fingerprint(&project_path, &project_root)
        .map_err(|error| Failure::new("internal", format!("{error:#}"), false, "context"))?;
    let context = state.insert_context(BoundContext {
        id: 0,
        initialized: false,
        project: project_path.display().to_string(),
        root: project_root.display().to_string(),
        experience: project_root.display().to_string(),
        source: project_root.join("src").display().to_string(),
        resource_lease: None,
        place_id: None,
        game_id: None,
        selector: String::new(),
        runtime_id: None,
        plugin_build: None,
        fingerprint,
    });
    serde_json::to_value(context)
        .map_err(|error| Failure::new("internal", error.to_string(), false, "bind"))
}

/// The place a project stores as its own: without a place in its manifest,
/// the place last opened or closed; then Live Sync's place; with neither,
/// its established pairing.
fn stored_target(
    opened: Option<StudioReopenTarget>,
    project_root: &Path,
    experience: &Path,
    manifest_place_id: Option<i64>,
) -> Result<Option<StudioReopenTarget>> {
    if opened.is_some() {
        return Ok(opened);
    }
    let enabled_target = super::live::saved_studio_target_for_root(project_root)?;
    if enabled_target.is_some() || manifest_place_id.is_some() {
        return Ok(enabled_target);
    }
    // Stopping Live Sync removes its enabled marker, not the project's
    // established pairing. Reuse that identity without starting sync.
    super::reconcile::saved_studio_target_for_root(project_root, experience)
}

/// The project's own place: its manifest's place, else the place it stores.
/// One on Roblox that was only opened here gives way to the next one.
pub(super) fn own_place(
    state: &State,
    context: &BoundContext,
) -> Result<Option<StudioReopenTarget>> {
    let root = Path::new(&context.root);
    let identity = resolve_experience_place(root, None)?;
    if let Some(place) = identity.filter(|place| place.place_id.is_some()) {
        return Ok(Some(StudioReopenTarget {
            file: None,
            game_id: place.game_id,
            place_id: place.place_id,
        }));
    }
    let opened = state.studio_target(context);
    stored_target(
        opened.filter(|opened| opened.file.is_some()),
        root,
        Path::new(&context.experience),
        None,
    )
}

pub(super) fn bind(
    state: &State,
    bridge: &BridgeServer,
    parameters: &Value,
) -> std::result::Result<Value, Failure> {
    bind_with(state, Some(bridge), parameters)
}

/// Binds as a daemon with no Studio connected would, for a check that runs
/// no daemon.
pub(super) fn bind_offline(
    state: &State,
    parameters: &Value,
) -> std::result::Result<Value, Failure> {
    bind_with(state, None, parameters)
}

fn bind_with(
    state: &State,
    bridge: Option<&BridgeServer>,
    parameters: &Value,
) -> std::result::Result<Value, Failure> {
    let object = object(parameters)?;
    let root = PathBuf::from(string(object, "root").unwrap_or_else(|| ".".to_string()));
    if !root.is_absolute() {
        return Err(Failure::new(
            "bad_req",
            "bind p.root must be an absolute path",
            false,
            "bind",
        ));
    }
    let root = canonical_path(&root)
        .map_err(|error| Failure::new("no_project", format!("{error:#}"), false, "project-init"))?;
    let explicit_project = string(object, "project").map(PathBuf::from).map(|project| {
        if project.is_absolute() {
            project
        } else {
            root.join(project)
        }
    });
    let requested_place = string(object, "place").filter(|value| !value.trim().is_empty());
    let resource_lease = object
        .get("resourceLease")
        .filter(|value| !value.is_null())
        .map(|value| serde_json::from_value::<renium_plugin_sdk::lease::Claim>(value.clone()))
        .transpose()
        .map_err(|error| Failure::new("bad_req", error.to_string(), false, "bind"))?;
    let requested_runtime = string(object, "runtime");
    if object.get("experienceOnly").and_then(Value::as_bool) == Some(true)
        && let Some(experience) = find_experience_root(&root).map_err(bind_project_failure)?
    {
        let project = experience.join("renium.experience.json");
        let fingerprint = fingerprint(&project, &experience).map_err(bind_project_failure)?;
        let context = state.insert_context(BoundContext {
            id: 0,
            initialized: false,
            project: project.display().to_string(),
            root: experience.display().to_string(),
            experience: experience.display().to_string(),
            source: String::new(),
            place_id: None,
            game_id: None,
            resource_lease,
            selector: String::new(),
            runtime_id: None,
            plugin_build: None,
            fingerprint,
        });
        return serde_json::to_value(context)
            .map_err(|error| Failure::new("internal", error.to_string(), false, "bind"));
    }
    let selected_root = if explicit_project.is_none() {
        let selected = match resolve_experience_place(&root, requested_place.as_deref()) {
            Ok(place) => place,
            Err(error) if requested_place.is_none() => {
                let clients = bridge.map(BridgeServer::edit_clients);
                let mut connected = studio_candidates_from(&clients.unwrap_or_default(), "");
                if let Some(runtime) = requested_runtime.as_deref() {
                    connected.retain(|entry| {
                        entry.get("runtimeId").and_then(Value::as_str) == Some(runtime)
                    });
                }
                let mut seen = HashSet::new();
                let mut matches = connected
                    .iter()
                    .filter_map(|entry| {
                        let selector = client_selector(entry)?;
                        let place = resolve_experience_place(&root, Some(&selector))
                            .ok()
                            .flatten()?;
                        seen.insert(place.root.clone())
                            .then(|| (entry.clone(), place))
                    })
                    .collect::<Vec<_>>();
                match matches.len() {
                    0 => return Err(bind_project_failure(error)),
                    1 => matches.pop().map(|(_, place)| place),
                    _ => {
                        let clients = matches
                            .into_iter()
                            .map(|(client, _)| client)
                            .collect::<Vec<_>>();
                        return Err(ambiguous_studios(&clients));
                    }
                }
            }
            Err(error) => return Err(bind_project_failure(error)),
        };
        selected.map_or_else(|| root.clone(), |place| place.root)
    } else {
        root.clone()
    };
    let direct_project = explicit_project
        .clone()
        .unwrap_or_else(|| selected_root.join(config::PROJECT_FILE_NAME));
    if object.get("bootstrap").and_then(Value::as_bool) == Some(true) && !direct_project.is_file() {
        return bootstrap(state, &root);
    }
    // A command never turns the folder it runs from into a project; `rbx init`
    // and `-r DIR` do that on purpose. Nested place folders carry their own
    // project file, so the nearest one is the right one.
    let loaded = config::load_project(explicit_project.as_deref(), Some(&selected_root))
        .map_err(|error| Failure::new("no_project", format!("{error:#}"), false, "project-init"))?;
    let project_root = canonical_path(&loaded.root).map_err(|error| {
        Failure::new(
            "no_project",
            format!("{error:#}"),
            false,
            "project-validate",
        )
    })?;
    let project_path = canonical_path(&loaded.path).map_err(|error| {
        Failure::new(
            "no_project",
            format!("{error:#}"),
            false,
            "project-validate",
        )
    })?;
    let identity = resolve_experience_place(&project_root, None).map_err(|error| {
        Failure::new(
            "no_project",
            format!("{error:#}"),
            false,
            "project-validate",
        )
    })?;
    let experience = identity.as_ref().map_or_else(
        || project_root.clone(),
        |place| place.experience_root.clone(),
    );
    if let Some(bridge) = bridge {
        super::reconcile::follow_names(state, bridge, &project_path, &project_root);
    }
    let manifest_game_id = identity.as_ref().and_then(|place| place.game_id);
    let manifest_place_id = identity.as_ref().and_then(|place| place.place_id);
    let opened = match manifest_place_id {
        Some(_) => None,
        None => state.studio_target_for_project(&project_path, &project_root),
    };
    let saved_target = stored_target(opened, &project_root, &experience, manifest_place_id)
        .map_err(|error| {
            Failure::new(
                "no_project",
                format!("{error:#}"),
                false,
                "project-validate",
            )
        })?;
    let selector = runtime_selector(
        requested_place.as_deref(),
        identity.as_ref(),
        saved_target.as_ref(),
    );
    let has_place = manifest_place_id.is_some() || saved_target.is_some();
    let names_place = requested_place.is_some() || has_place;
    let refused = std::cell::Cell::new(None);
    let candidates = by_known_windows(bridge, |known| {
        let mut candidates = match bridge {
            Some(bridge) if object.get("projectOnly").and_then(Value::as_bool) != Some(true) => {
                studio_candidates(bridge, &selector, known)?
            }
            _ => Vec::new(),
        };
        if let Some(runtime) = requested_runtime.as_deref() {
            candidates
                .retain(|entry| entry.get("runtimeId").and_then(Value::as_str) == Some(runtime));
        } else if requested_place.is_none()
            && manifest_place_id.is_none()
            && let Some(target) = saved_target.as_ref()
            && let Some(bridge) = bridge
        {
            candidates.retain(|entry| client_matches_saved_target(bridge, entry, target, known));
        }
        if let (Some(bridge), None) = (bridge, &requested_runtime) {
            stay_in_opened_studio(bridge, &project_root, &mut candidates, known);
        }
        candidates.retain(|entry| {
            let place = entry.get("placeId").and_then(Value::as_i64).unwrap_or(0);
            let reason = loaded.project.refuses_place(place);
            refused.set(reason.map(|reason| (place, reason)).or(refused.get()));
            reason.is_none()
        });
        // Older sessions may predate the persisted `rbx so` target. An OS-reported
        // absolute document path in this root still identifies its local project.
        if (candidates.len() > 1 || !names_place) && requested_runtime.is_none() {
            candidates =
                prefer_project_local_file(candidates, &project_root, !names_place, |entry| {
                    client_local_file(bridge?, entry, known)
                });
        }
        Ok(candidates)
    })?;
    if candidates.len() > 1 {
        return Err(ambiguous_studios(&candidates));
    }
    let candidate = candidates.first();
    if let (None, Some((place, reason))) = (candidate, refused.get()) {
        let file = loaded.tree_file();
        let file = file.strip_prefix(&project_root).unwrap_or(&file).display();
        return Err(Failure::new(
            "bad_req",
            format!("This project does not go into place {place}: {reason} in {file}."),
            false,
            "bind",
        ));
    }
    if let Some(client) = candidate {
        let _ = workflows::keep_place_facts(&project_root, client);
        if has_place
            && requested_place.is_none()
            && let (Some(bridge), Some(runtime)) = (bridge, client["runtimeId"].as_str())
        {
            bridge.remember_project(runtime, &project_root);
        }
    }
    // Pin reconnects to the published identity or absolute local document.
    let selector = candidate
        .and_then(client_selector)
        .or_else(|| {
            candidate
                .and_then(|entry| client_local_file(bridge?, entry, true))
                .map(|file| file.display().to_string())
        })
        .unwrap_or(selector);
    let runtime_id = candidate
        .and_then(|entry| entry.get("runtimeId"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let plugin_build = candidate
        .and_then(|entry| entry.get("bridgeBuildUnix"))
        .and_then(Value::as_i64);
    let opened_place = string(object, "opens")
        .and_then(|text| super::published_place(&text))
        .map(|(_, place)| place);
    let place_id = opened_place
        .or_else(|| {
            requested_place.as_deref().and_then(|value| {
                value
                    .rsplit_once(':')
                    .map_or(value, |(_, id)| id)
                    .parse::<i64>()
                    .ok()
            })
        })
        .or_else(|| {
            candidate
                .and_then(|entry| entry.get("placeId"))
                .and_then(Value::as_i64)
        })
        .or(manifest_place_id)
        .or_else(|| saved_target.as_ref().and_then(|target| target.place_id));
    crate::plugins::verify_place_lease(place_id, resource_lease.as_ref())
        .map_err(|error| Failure::new("resource_owned", format!("{error:#}"), false, "bind"))?;
    let candidate_id = |key: &str| candidate.and_then(|entry| entry.get(key)?.as_i64());
    let own_place = place_id == manifest_place_id;
    let game_id = [
        requested_place
            .as_deref()
            .and_then(super::published_selector)
            .map(|(game, place)| (Some(game), Some(place))),
        Some((candidate_id("gameId"), candidate_id("placeId"))),
        own_place.then_some((manifest_game_id, place_id)),
        saved_target
            .as_ref()
            .map(|target| (target.game_id, target.place_id)),
    ]
    .into_iter()
    .flatten()
    .find_map(|(game, place)| game.filter(|_| place == place_id));
    let fingerprint = fingerprint(&project_path, &experience).map_err(|error| {
        Failure::new(
            "no_project",
            format!("{error:#}"),
            false,
            "project-validate",
        )
    })?;
    let context = state.insert_context(BoundContext {
        id: 0,
        initialized: true,
        project: project_path.display().to_string(),
        root: project_root.display().to_string(),
        experience: experience.display().to_string(),
        source: project_root
            .join(&loaded.project.source_root)
            .display()
            .to_string(),
        place_id,
        game_id,
        resource_lease,
        selector,
        runtime_id,
        plugin_build,
        fingerprint,
    });
    if let (Some(bridge), Some(client)) = (bridge, candidate) {
        let _ = super::reconcile::note_open_place(&context, bridge, client);
    }
    // The lease was verified against this place above; confirm it so a leased
    // caller knows this daemon enforces ownership on every later operation.
    let protected = context.resource_lease.is_some();
    let mut response = serde_json::to_value(context)
        .map_err(|error| Failure::new("internal", error.to_string(), false, "bind"))?;
    if protected {
        response["resourceLeaseProtected"] = json!(true);
    }
    Ok(response)
}

pub(super) fn resolve_project(
    state: &State,
    id: u64,
) -> std::result::Result<BoundContext, Failure> {
    let context = state
        .context(id)
        .ok_or_else(|| Failure::new("stale_cx", "Context is no longer valid", false, "bind"))?;
    crate::plugins::verify_place_lease(context.place_id, context.resource_lease.as_ref())
        .map_err(|error| Failure::new("resource_owned", format!("{error:#}"), false, "bind"))?;
    let fingerprint = fingerprint(Path::new(&context.project), Path::new(&context.experience))
        .map_err(|_| {
            state.remove_context(id);
            Failure::new("stale_cx", "Project identity changed", false, "bind")
        })?;
    if fingerprint != context.fingerprint {
        state.remove_context(id);
        return Err(Failure::new(
            "stale_cx",
            "Project identity changed",
            false,
            "bind",
        ));
    }
    Ok(context)
}

pub(super) fn resolve(
    state: &State,
    bridge: &BridgeServer,
    id: u64,
) -> std::result::Result<BoundContext, Failure> {
    let mut context = resolve_project(state, id)?;
    if let Some(runtime_id) = context.runtime_id.as_deref() {
        let candidates = studio_candidates_from(&bridge.clients_of(runtime_id), "");
        if let Some(candidate) = candidates
            .iter()
            .find(|entry| entry.get("runtimeId").and_then(Value::as_str) == Some(runtime_id))
        {
            if candidate.get("bridgeBuildUnix").and_then(Value::as_i64) != context.plugin_build {
                return Err(Failure::new(
                    "stale_cx",
                    "The selected Studio plugin build changed",
                    true,
                    "bind",
                ));
            }
        } else {
            let candidates = own_project_candidates(bridge, &context)?;
            if candidates.len() > 1 {
                return Err(ambiguous_studios(&candidates));
            }
            let Some(candidate) = candidates.first() else {
                return Err(Failure::new(
                    "no_studio",
                    "The selected Studio runtime disconnected",
                    true,
                    "studios",
                ));
            };
            let replacement_id = candidate
                .get("runtimeId")
                .and_then(Value::as_str)
                .context("Replacement Studio runtime omitted its identity")
                .map_err(|error| Failure::new("no_studio", error.to_string(), true, "studios"))?;
            context = state
                .attach_context_runtime(
                    id,
                    replacement_id.to_string(),
                    candidate.get("bridgeBuildUnix").and_then(Value::as_i64),
                )
                .unwrap_or(context);
        }
    } else {
        let candidates = own_project_candidates(bridge, &context)?;
        if candidates.len() > 1 {
            return Err(ambiguous_studios(&candidates));
        }
        if let Some(candidate) = candidates.first()
            && let Some(runtime_id) = candidate.get("runtimeId").and_then(Value::as_str)
        {
            context = state
                .attach_context_runtime(
                    id,
                    runtime_id.to_string(),
                    candidate.get("bridgeBuildUnix").and_then(Value::as_i64),
                )
                .unwrap_or(context);
        }
    }
    Ok(context)
}

/// The Studios that can answer for a bound context whose runtime is not
/// pinned: same-named windows whose documents belong to other projects fall
/// away before the remaining ones count as ambiguous.
fn own_project_candidates(
    bridge: &BridgeServer,
    context: &BoundContext,
) -> std::result::Result<Vec<Value>, Failure> {
    by_known_windows(Some(bridge), |known| {
        let mut candidates = studio_candidates(bridge, &context.selector, known)?;
        let root = canonical_path(Path::new(&context.root))
            .unwrap_or_else(|_| PathBuf::from(&context.root));
        stay_in_opened_studio(bridge, &root, &mut candidates, known);
        if candidates.len() > 1 || context.selector.is_empty() {
            candidates = prefer_project_local_file(
                candidates,
                &root,
                context.selector.is_empty(),
                |entry| client_local_file(bridge, entry, known),
            );
        }
        Ok(candidates)
    })
}

pub(crate) fn select_for_thread(context: &BoundContext) -> Selection {
    crate::app::context::select_automation_for_thread(
        context.runtime_id.clone(),
        PathBuf::from(&context.project),
        (!context.selector.is_empty()).then(|| context.selector.clone()),
    )
}

pub(super) fn source_dir(context: &BoundContext) -> Result<PathBuf> {
    let relative = Path::new(&context.source)
        .strip_prefix(&context.root)
        .context("Bound source root is outside the project root")?;
    Ok(if relative.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        relative.to_path_buf()
    })
}

pub(super) fn path(context: &BoundContext, path: PathBuf) -> PathBuf {
    crate::system::files::absolutize_under(Path::new(&context.root), &path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Live Sync sends such a value by itself. Another identity would end it,
    /// and the next start compares the whole place.
    #[test]
    fn a_value_in_the_project_file_leaves_it_the_same_project() {
        let root = crate::tests::support::temp_dir("project-identity");
        let file = root.join("default.project.json");
        let of = |lighting: &str, path: &str| {
            let tree = format!(
                r#"{{"$className":"DataModel","Lighting":{lighting},"ReplicatedStorage":{{"$path":"{path}"}}}}"#
            );
            fs::write(&file, format!(r#"{{"name":"P","tree":{tree}}}"#)).unwrap();
            fingerprint(&file, &root).unwrap()
        };
        let noon = r#"{"$properties":{"ClockTime":12},"Sky":{"$className":"Sky"}}"#;
        let night = r#"{"$properties":{"ClockTime":0},"Sky":{"$className":"Sky","$tags":["a"]}}"#;
        let sun = r#"{"$properties":{"ClockTime":12},"Sky":{"$className":"SunRaysEffect"}}"#;
        let first = of(noon, "src");
        assert_eq!(first, of(night, "src"));
        assert_ne!(first, of(sun, "src"));
        assert_ne!(first, of(noon, "other"));

        of(noon, "src");
        let whole = fs::read(&file).unwrap();
        fs::write(&file, &whole[..whole.len() / 2]).unwrap();
        let saved = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(20));
                fs::write(&file, &whole).unwrap();
            });
            fingerprint(&file, &root).unwrap()
        });
        assert_eq!(first, saved, "a file that is being saved");
    }

    #[test]
    fn studio_window_names_resolve_place1_without_guessing_or_changing_model_names() {
        let clients = vec![
            json!({"runtimeId":"dte", "role":"edit", "gameId":10, "placeId":20, "placeName":"Place1"}),
            json!({"runtimeId":"baseplate", "role":"edit", "gameId":10, "placeId":30, "placeName":"Place1"}),
            json!({"runtimeId":"player", "role":"play-client", "placeName":"DTE"}),
        ];
        let lookup = |runtime: &str| {
            Some(format!(
                "{} - Roblox Studio",
                if runtime == "dte" { "DTE" } else { "Baseplate" }
            ))
        };
        let matches = studio_candidates_with_titles(&clients, " dTe ", lookup);
        assert_eq!(matches.len(), 1);
        assert_eq!(matches[0]["runtimeId"], "dte");
        assert_eq!(matches[0]["placeName"], "Place1");
        assert_eq!(matches[0]["studioName"], "DTE");
        assert!(studio_candidates_from(&clients, "Place1").is_empty());
        let pinned = client_selector(&matches[0]).unwrap();
        assert_eq!(pinned, "10:20");
        assert_eq!(
            studio_candidates_from(&clients, &pinned)[0]["runtimeId"],
            "dte"
        );
        assert!(studio_candidates_with_titles(&clients, "missing", lookup).is_empty());
        assert!(studio_candidates_with_titles(&clients, "DTE", |_| None).is_empty());
        assert!(studio_candidates_with_titles(&clients, "DTE", |_| Some("DTE".into())).is_empty());
        for selector in ["", "20", "10:20", "40", "10:40"] {
            studio_candidates_with_titles(&clients, selector, |_| {
                panic!("IDs and unfiltered inventory must not read window titles")
            });
        }
        assert!(client_selector(&json!({"gameId":0, "placeId":0})).is_none());
    }

    /// Several places without one chosen is another refusal than no project,
    /// and only a command that makes projects gets along without one.
    #[test]
    fn a_folder_without_a_chosen_project_says_what_is_missing() {
        let root = crate::tests::support::temp_dir("bind-without-project");
        let bound = |asked: Value| {
            let mut asked = asked;
            asked["root"] = json!(root);
            bind_offline(&State::default(), &asked).map_err(|failure| failure.0.c)
        };
        let made = bound(json!({"bootstrap": true})).unwrap();
        assert_eq!(made["initialized"], json!(false), "{made}");
        assert!(!root.join(config::PROJECT_FILE_NAME).exists());

        for place in ["arena", "lobby"] {
            fs::create_dir(root.join(place)).unwrap();
        }
        let places = json!({"arena": {"root": "arena"}, "lobby": {"root": "lobby"}});
        let manifest = root.join(crate::project::experience::EXPERIENCE_FILE);
        fs::write(&manifest, json!({ "places": places }).to_string()).unwrap();
        assert_eq!(bound(json!({})).unwrap_err(), "ambiguous_place");
        assert_eq!(bound(json!({"place": "shop"})).unwrap_err(), "no_project");
        let all = bound(json!({"experienceOnly": true})).unwrap();
        assert!(
            all["project"]
                .as_str()
                .unwrap()
                .ends_with("renium.experience.json"),
            "{all}"
        );
    }

    /// On a Mac Studio names its document below `/System/Volumes/Data`.
    #[cfg(unix)]
    #[test]
    fn a_project_reached_over_another_path_has_its_own_studio() {
        let base = crate::tests::support::temp_dir("project-over-link");
        let [own, other, beside] = ["own", "other", "beside"].map(|name| base.join(name));
        for root in [&own, &other, &beside] {
            fs::create_dir(root).unwrap();
            fs::write(root.join("renium.project.jsonc"), "{}").unwrap();
            fs::write(root.join("Place.rbxl"), "").unwrap();
        }
        // A second worktree of the same repository.
        let second = own.join(".git/worktrees/beside");
        fs::create_dir_all(&second).unwrap();
        fs::write(second.join("commondir"), "../..\n").unwrap();
        fs::write(
            beside.join(".git"),
            format!("gitdir: {}\n", second.display()),
        )
        .unwrap();
        let linked = base.join("linked");
        std::os::unix::fs::symlink(&own, &linked).unwrap();
        for root in [&own, &linked] {
            let kept = prefer_project_local_file(
                vec![
                    json!({"at": other}),
                    json!({"at": beside}),
                    json!({"at": own}),
                ],
                root,
                true,
                |entry| Some(Path::new(entry["at"].as_str()?).join("Place.rbxl")),
            );
            assert_eq!(kept, [json!({"at": own})], "{}", root.display());
        }
    }

    #[test]
    fn studio_window_lookup_excludes_runtimes_closed_during_the_query() {
        let clients = vec![
            json!({"runtimeId":"closing", "role":"edit", "placeId":0}),
            json!({"runtimeId":"wanted", "role":"edit", "placeId":0}),
        ];
        for closing_title in [
            Ok(Some("Fixture - Roblox Studio".into())),
            Err(anyhow::anyhow!("no accessibility windows")),
        ] {
            let mut closing_title = Some(closing_title);
            let candidates = studio_candidates_with_current_titles(
                &clients,
                "Fixture",
                |id, _| {
                    if id == "closing" {
                        closing_title.take().unwrap()
                    } else {
                        Ok(Some("Fixture - Roblox Studio".into()))
                    }
                },
                || vec![clients[1].clone()],
            )
            .unwrap_or_else(|error| panic!("{}", error.0.m));
            assert_eq!(candidates.len(), 1);
            assert_eq!(candidates[0]["runtimeId"], "wanted");
        }
        // A live but inaccessible document still makes name targeting unsafe.
        let failure = studio_candidates_with_current_titles(
            &clients,
            "Fixture",
            |id, _| {
                if id == "closing" {
                    Err(anyhow::anyhow!("accessibility permission denied"))
                } else {
                    Ok(Some("Fixture - Roblox Studio".into()))
                }
            },
            || clients.clone(),
        )
        .unwrap_err();
        assert_eq!(failure.0.c, "studio_name_unavailable");
        let candidates = studio_candidates_with_current_titles(
            &clients,
            "Fixture",
            |_, _| Ok(Some("Fixture - Roblox Studio".into())),
            || clients.clone(),
        )
        .unwrap_or_else(|error| panic!("{}", error.0.m));
        assert_eq!(candidates.len(), 2);
        for selector in ["", "20", "10:20"] {
            let _ = studio_candidates_with_current_titles(
                &clients,
                selector,
                |_, _| panic!("ID targeting must not inspect titles"),
                || panic!("ID targeting needs only the original inventory"),
            );
        }
    }

    #[test]
    fn a_studio_without_a_name_stops_only_what_can_mean_it() {
        let own = r"C:\game\Own.rbxl";
        let studio = |id: &str, name: &str| json!({"runtimeId": id, "role": "edit", "placeId": 0, "placeName": name});
        for (nameless, own_is_open, selector, found, looks) in [
            ("Other.rbxl", true, own, Some(1), 1),
            ("Other.rbxl", false, own, Some(0), 1),
            ("Other.rbxl", true, "own", Some(1), 1),
            ("Place1", false, "own", None, 2),
            ("OWN.rbxl", true, own, None, 2),
            ("", true, own, None, 2),
        ] {
            let mut clients = vec![studio("nameless", nameless)];
            if own_is_open {
                clients.push(studio("own", "Own.rbxl"));
            }
            let mut asked = Vec::new();
            let candidates = studio_candidates_with_current_titles(
                &clients,
                selector,
                |id, again| match id {
                    "own" => Ok(Some(format!("{own} - Roblox Studio"))),
                    _ => {
                        asked.push(again);
                        Err(anyhow::anyhow!("no window"))
                    }
                },
                || clients.clone(),
            );
            let case = format!("{selector} beside {nameless:?}");
            assert_eq!(candidates.ok().map(|found| found.len()), found, "{case}");
            assert_eq!(asked, [false, true][..looks], "{case}");
        }
    }

    #[test]
    fn a_known_window_answers_for_its_session_alone() {
        let client = |runtime: &str, name: &str| {
            session_of(&json!({"runtimeId": runtime, "placeId": 0, "placeName": name}))
        };
        let shown = ShownWindow {
            session: client("one", "a.rbxl"),
            #[cfg(not(target_os = "linux"))]
            title: "a.rbxl - Roblox Studio".into(),
            file: Some("a.rbxl".into()),
            asked: Instant::now(),
        };
        SHOWN.lock_recover().insert(u32::MAX, shown);
        let file = |session: &str| known_window(u32::MAX, session, true)?.file;
        assert!(file(&client("one", "a.rbxl")).is_some());
        assert_eq!(file(&client("another place", "a.rbxl")), None);
        assert_eq!(file(&client("one", "saved as b.rbxl")), None);

        for (found, asked) in [
            (1, vec![true]),
            (0, vec![true, false]),
            (2, vec![true, false]),
        ] {
            let looks = std::cell::RefCell::new(Vec::new());
            let _ = by_known_windows(None, |known| {
                looks.borrow_mut().push(known);
                Ok(vec![json!({}); found])
            });
            assert_eq!(looks.into_inner(), asked, "{found} found");
        }
    }

    #[test]
    fn manifest_aliases_bind_by_id_even_when_studio_reports_place1() {
        let root = crate::tests::support::temp_dir("context-alias");
        fs::create_dir(root.join("baseplate")).unwrap();
        fs::create_dir(root.join("lobby")).unwrap();
        fs::write(
            root.join("renium.experience.json"),
            json!({"gameId": 10, "places": {
                "baseplate": {"placeId": 20, "name": "Published Baseplate", "root": "baseplate"},
                "lobby": {"placeId": 30, "root": "lobby"},
                "arena": {"placeId": 0, "root": "lobby"}
            }})
            .to_string(),
        )
        .unwrap();
        let clients = vec![
            json!({"runtimeId":"wanted", "role":"edit", "gameId":10, "placeId":20, "placeName":"Place1"}),
            json!({"runtimeId":"other", "role":"edit", "gameId":10, "placeId":30, "placeName":"Baseplate"}),
        ];
        for requested in [
            "baseplate",
            " BASEPLATE ",
            "Published Baseplate",
            "20",
            "10:20",
        ] {
            let identity = resolve_experience_place(&root, Some(requested))
                .unwrap()
                .unwrap();
            let selector = runtime_selector(Some(requested), Some(&identity), None);
            assert_eq!(selector, "10:20", "{requested}");
            let matches = studio_candidates_from(&clients, &selector);
            assert_eq!(matches.len(), 1);
            assert_eq!(matches[0]["runtimeId"], "wanted");
            // An explicit target outside this project is not silently redirected.
            assert_eq!(
                runtime_selector(Some("10:30"), Some(&identity), None),
                "10:30"
            );
        }
        let mut identity = resolve_experience_place(&root, Some("baseplate"))
            .unwrap()
            .unwrap();
        identity.game_id = None;
        assert_eq!(
            runtime_selector(Some("baseplate"), Some(&identity), None),
            "20"
        );
        identity.place_id = None;
        let saved = StudioReopenTarget {
            file: None,
            game_id: Some(10),
            place_id: Some(20),
        };
        assert_eq!(
            runtime_selector(Some("baseplate"), Some(&identity), Some(&saved)),
            "10:20"
        );
        assert_eq!(
            runtime_selector(Some("baseplate"), Some(&identity), None),
            "baseplate"
        );
        assert_eq!(runtime_selector(Some("Place1"), None, None), "Place1");
        let unpublished = resolve_experience_place(&root, Some("arena"));
        assert_eq!(unpublished.unwrap().unwrap().place_id, None);
    }

    #[test]
    fn duplicate_local_names_use_the_project_document_path() {
        let root = crate::tests::support::temp_dir("local-project-selection");
        for name in ["one", "two"] {
            fs::create_dir(root.join(name)).unwrap();
            fs::write(root.join(name).join("place.rbxl"), []).unwrap();
        }
        let project = canonical_path(&root).unwrap().join("two");
        let project_in = |folder: &Path| {
            fs::create_dir_all(folder).unwrap();
            fs::write(folder.join(config::PROJECT_FILE_NAME), "{}").unwrap();
        };
        let git = root.join("main/.git/worktrees/tree");
        fs::create_dir_all(&git).unwrap();
        fs::write(git.join("commondir"), "../..\n").unwrap();
        fs::create_dir(root.join("tree")).unwrap();
        let link = format!("gitdir: {}\n", git.display());
        fs::write(root.join("tree/.git"), link).unwrap();
        for project in ["two", "main/lobby", "main/arena", "tree/lobby"] {
            project_in(&root.join(project));
        }
        // Each Studio by the file it has open, or by the project known to have it.
        let known = root.join("main/lobby").display().to_string();
        let studio = |file: &str| match file {
            "published" => json!({ "runtimeId": file, "project": known }),
            _ => json!({ "runtimeId": file }),
        };
        let document = |entry: &Value| {
            let file = entry["runtimeId"].as_str().unwrap();
            file.contains('.').then(|| root.join(file))
        };
        let [one, two] = ["one/place.rbxl", "two/place.rbxl"];
        let [lobby, built] = [
            "main/lobby/place.rbxl",
            "main/lobby/.renium/build/studio.rbxl",
        ];
        for (own, named, open, chosen) in [
            ("two", false, vec![one, two], vec![two]),
            ("two", false, vec![one, "new"], vec![one, "new"]),
            ("elsewhere", false, vec![one, two], vec![one]),
            ("elsewhere", false, vec![two], vec![]),
            ("elsewhere", false, vec![built, "published"], vec![]),
            ("elsewhere", true, vec![one, two], vec![one, two]),
            ("main/arena", false, vec![lobby, "published"], vec![]),
            (
                "main/lobby",
                false,
                vec![one, "published"],
                vec!["published"],
            ),
            ("tree/lobby", false, vec![one, lobby], vec![lobby]),
            ("tree/lobby", false, vec![built], vec![built]),
            (
                "tree/lobby",
                false,
                vec!["published", two],
                vec!["published"],
            ),
        ] {
            let clients = open.iter().map(|file| studio(file)).collect::<Vec<_>>();
            fs::create_dir_all(root.join(own)).unwrap();
            let kept = prefer_project_local_file(clients, &root.join(own), !named, document);
            let kept = kept
                .iter()
                .map(|entry| entry["runtimeId"].as_str().unwrap());
            assert_eq!(kept.collect::<Vec<_>>(), chosen, "{own} beside {open:?}");
        }
        let target = StudioReopenTarget {
            file: Some(project.join("place.rbxl")),
            game_id: Some(0),
            place_id: Some(0),
        };
        assert_eq!(
            runtime_selector(None, None, Some(&target)),
            target.file.unwrap().display().to_string()
        );
    }

    #[test]
    fn studio_window_names_override_model_names_and_preserve_ambiguity() {
        let clients = vec![
            json!({"runtimeId":"one", "role":"edit", "placeId":20, "placeName":"DTE"}),
            json!({"runtimeId":"two", "role":"edit", "placeId":30, "placeName":"Place1"}),
            json!({"runtimeId":"two", "role":"edit", "placeId":30, "placeName":"Place1"}),
        ];
        let selected = studio_candidates_with_titles(&clients, "DTE", |runtime| {
            Some(format!(
                "{} - Roblox Studio",
                if runtime == "one" { "Baseplate" } else { "DTE" }
            ))
        });
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0]["runtimeId"], "two");
        assert!(studio_candidates_with_titles(&clients, "DTE", |_| None).is_empty());
        let candidates =
            studio_candidates_with_titles(&clients, "DTE", |_| Some("DTE - Roblox Studio".into()));
        assert_eq!(candidates.len(), 2);
        let with_tab = studio_candidates_with_titles(&clients, "DTE", |runtime| {
            Some(format!(
                "{} - Main - Roblox Studio",
                if runtime == "one" { "Baseplate" } else { "DTE" }
            ))
        });
        assert_eq!(with_tab.len(), 1);
        assert_eq!(with_tab[0]["studioName"], "DTE");
        assert_eq!(ambiguous_studios(&candidates).0.c, "ambiguous_place");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_studio_saved_in_another_folder_has_no_lock_in_the_first() {
        let folder = crate::tests::support::temp_dir("context-saved-as");
        let (first, second) = (folder.join("one"), folder.join("two"));
        let locks = [&first, &second, &folder.join("AutoSaves")].map(|folder| {
            fs::create_dir_all(folder).unwrap();
            fs::File::create(folder.join("place.rbxl.lock")).unwrap()
        });
        let [first_lock, second_lock, recovery] = locks;
        let (first, second) = (first.join("place.rbxl"), second.join("place.rbxl"));
        let holds = |place| has_locked(std::process::id(), place);
        assert!(holds(&first) && holds(&second));
        drop(first_lock);
        assert!(!holds(&first) && holds(&second));
        drop(second_lock);
        assert!(holds(&first), "nothing tells against it");
        drop(recovery);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_studio_in_wine_is_found_by_the_name_its_plugin_tells() {
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};

        // What it says of this process, the Studios of other tests would show.
        let name =
            "automation::context::tests::a_studio_in_wine_is_found_by_the_name_its_plugin_tells";
        if !crate::tests::support::runs_in_its_own_process(name) {
            return;
        }
        let bridge = fixture();
        let _studios = [("one", 555), ("two", 556)]
            .map(|(runtime, place)| connect(&bridge, 0, edit_info(runtime, place)));
        let found = studio_candidates(&bridge, "place-556", true).unwrap_or_default();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0]["runtimeId"], "two");
        let (own, session) = (std::process::id(), session_of(&found[0]));
        assert!(
            known_window(own, &session, true).is_some(),
            "the next command would look at the window again"
        );

        // It is saved under the same name in another folder.
        let folder = crate::tests::support::temp_dir("context-saved-as");
        let _lock = fs::File::create(folder.join("place.rbxl.lock")).unwrap();
        for (known, looks) in [("before", 2), ("", 1)] {
            let known = folder.join(known).join("place.rbxl");
            let mut shown = look_at_window(own, session.clone()).unwrap();
            shown.file = Some(known);
            SHOWN.lock_recover().insert(own, shown);
            let looked = std::cell::Cell::new(0);
            let _ = by_known_windows(Some(&bridge), |_| {
                looked.set(looked.get() + 1);
                Ok(found.clone())
            });
            assert_eq!(looked.get(), looks);
        }
    }
}
