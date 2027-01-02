//! A place that its open Studio saved or published under another name stays the
//! project's: commands, the last sync and Live Sync go on with it.

use super::*;
use crate::automation::State;
use crate::automation::commands::target_name;
use crate::system::files::read_file_if_present;

/// What the open Studios of a project had open when it last looked, by their
/// sessions, which end with the place that is open; each with its process.
type OpenPlaces = BTreeMap<String, (u32, PairIdentity)>;

fn open_places_path(root: &Path) -> PathBuf {
    root.join(".renium").join("open-places.json")
}

fn open_places(root: &Path) -> OpenPlaces {
    let bytes = fs::read(open_places_path(root)).ok();
    (bytes.and_then(|bytes| serde_json::from_slice(&bytes).ok())).unwrap_or_default()
}

fn write_open_places(root: &Path, mut places: OpenPlaces) -> Result<()> {
    places.retain(|_, (pid, _)| crate::daemon::is_process_alive(*pid));
    atomic_write_note(&open_places_path(root), &serde_json::to_vec(&places)?)
}

/// `project` with the place that `client` has open.
fn with_place_of(project: PairIdentity, bridge: &BridgeServer, client: &Value) -> PairIdentity {
    let [game_id, place_id] =
        ["gameId", "placeId"].map(|id| client[id].as_i64().filter(|id| *id > 0));
    let local_file = match (game_id, place_id) {
        (Some(_), Some(_)) => None,
        _ => bound_context::client_local_file(bridge, client, true)
            .and_then(|file| canonical_string(&file).ok()),
    };
    PairIdentity {
        game_id,
        place_id,
        local_file,
        ..project
    }
}

/// Notes the place that `context` was bound to in `client`.
pub(crate) fn note_open_place(
    context: &BoundContext,
    bridge: &BridgeServer,
    client: &Value,
) -> Result<()> {
    let root = Path::new(&context.root);
    let Some(runtime) = context.runtime_id.as_ref() else {
        return Ok(());
    };
    let mut places = open_places(root);
    if places.contains_key(runtime) || !root.join(".renium").is_dir() {
        return Ok(());
    }
    let project = PairIdentity {
        experience: canonical_string(Path::new(&context.experience))?,
        project: canonical_string(root)?,
        fingerprint: context.fingerprint.clone(),
        game_id: None,
        place_id: None,
        local_file: None,
    };
    let pid = bridge.studio_pid_for_runtime(BridgeTarget::Edit, runtime)?;
    let place = with_place_of(project, bridge, client);
    places.insert(runtime.clone(), (pid, place));
    write_open_places(root, places)
}

/// Has the project at `root` go on under the new names of its open places.
pub(crate) fn follow_names(state: &State, bridge: &BridgeServer, project: &Path, root: &Path) {
    /// Held for each project, so that what one command moves another finds.
    static FOLLOWED: Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>> = Mutex::new(BTreeMap::new());
    let followed = Arc::clone(FOLLOWED.lock_recover().entry(root.into()).or_default());
    let _followed = followed.lock_recover();
    let mut places = open_places(root);
    let mut renamed = false;
    for client in bridge.clients_where(|info, _| places.contains_key(&info.runtime_id)) {
        let runtime = client["runtimeId"].as_str().unwrap_or_default();
        let Some((_, was)) = places.get_mut(runtime) else {
            continue;
        };
        let now = with_place_of(was.clone(), bridge, &client);
        let target = now.target();
        if now.same_pair(was) || !target.names_a_place() {
            continue;
        }
        let left = state.live_sync().leave_name(root, runtime, [was, &now]);
        let _gate = bridge.acquire_edit_gate(Some(runtime), &root.to_string_lossy(), "live-sync");
        if let Err(error) = left.and_then(|()| move_last_sync(root, was, &now)) {
            log_global(1, format_args!("[renium] last sync not kept: {error:#}"));
        }
        crate::daemon::emit_request_notice(&format!(
            "Studio has this project's place open as {} now, and the project goes on with it.",
            target_name(&json!(target))
        ));
        state.follow_studio_target(project, root, &was.target(), target);
        *was = now;
        renamed = true;
    }
    if renamed && let Err(error) = write_open_places(root, places) {
        log_global(1, format_args!("[renium] open places not kept: {error:#}"));
    }
}

/// Keeps what was last synced with the place `was` for the place `now`. What
/// was known of `now` was the file or place that this one took the place of.
fn move_last_sync(root: &Path, was: &PairIdentity, now: &PairIdentity) -> Result<()> {
    let folder = root.join(".renium").join(RECORD_DIR);
    let [old, new] = [was, now].map(PairIdentity::pair_key);
    super::common_state::wait_until_settled(&pull_state_path(root, &old));
    let of = |key: &str| -> Result<Vec<String>> {
        let entries = reach(&folder, |at| unless_gone(fs::read_dir(at)))?
            .into_iter()
            .flatten();
        let names = entries.map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()));
        let own = |name: &String| name.split('.').next() == Some(key);
        names
            .filter(|name: &Result<_>| name.as_ref().map_or(true, own))
            .collect()
    };
    let kept = of(&old)?;
    if kept.is_empty() || !was.target().names_a_place() && !of(&new)?.is_empty() {
        return Ok(());
    }
    for name in of(&new)? {
        remove_path(&folder.join(name))?;
    }
    for name in kept {
        reach(folder.join(&name), |at| {
            fs::rename(at, folder.join(name.replacen(&old, &new, 1)))
        })?;
    }
    let record = folder.join(format!("{new}.rmp"));
    if let Some(bytes) = read_file_if_present(&record)?
        && let Ok(mut pair) = rmp_serde::from_slice::<PairRecord>(&bytes)
    {
        pair.identity = now.clone();
        atomic_write_file(&record, &rmp_serde::to_vec(&pair)?)?;
    }
    Ok(())
}
