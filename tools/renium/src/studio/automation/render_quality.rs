use super::*;
use clap::Args;
use serde::{Deserialize, Serialize};

const MAX_LEVEL: u8 = 21;

#[derive(Args)]
pub(crate) struct RenderQualityArgs {
    #[arg(
        default_value = "show",
        value_parser = parse_action,
        help = "show, set, max (both levels 21), auto (both automatic), restore, or a level 1-21 for both"
    )]
    pub(crate) action: String,
    #[arg(long, hide = true)]
    restore_guard: Option<String>,
    #[arg(
        value_name = "LEVEL",
        value_parser = parse_level,
        help = "With set: the level for both Edit and Play"
    )]
    level: Option<u8>,
    #[arg(
        short,
        long,
        help = "Play client name or index; changes that client's Studio process"
    )]
    player: Option<String>,
    #[arg(
        long,
        value_name = "LEVEL",
        value_parser = parse_level,
        help = "Edit-mode render quality: 1-21 or auto"
    )]
    edit: Option<u8>,
    #[arg(
        long,
        value_name = "LEVEL",
        value_parser = parse_level,
        help = "Play render quality: 1-21 or auto"
    )]
    play: Option<u8>,
    #[command(flatten)]
    bridge: BridgeConnectionArgs,
}

fn parse_action(text: &str) -> std::result::Result<String, String> {
    let known = ["show", "set", "max", "auto", "restore"].contains(&text);
    if known || parse_level(text).is_ok_and(|level| level > 0) {
        Ok(text.to_string())
    } else {
        Err(format!(
            "use show, set, max, auto, restore or a level from 1 to {MAX_LEVEL}"
        ))
    }
}

fn parse_level(text: &str) -> std::result::Result<u8, String> {
    let text = text.trim();
    if text.eq_ignore_ascii_case("auto") || text.eq_ignore_ascii_case("automatic") {
        return Ok(0);
    }
    match text.parse::<u8>() {
        Ok(level) if (1..=MAX_LEVEL).contains(&level) => Ok(level),
        _ => Err(format!("use a level from 1 to {MAX_LEVEL}, or auto")),
    }
}

#[derive(Args, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct QualityValues {
    #[serde(skip_serializing_if = "Option::is_none")]
    edit: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    play: Option<u8>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct QualityRequest {
    action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    restore_guard: Option<Value>,
    player: Option<String>,
    #[serde(default)]
    values: QualityValues,
}

impl QualityRequest {
    fn from_args(args: &RenderQualityArgs) -> Result<Self> {
        let both = |level| QualityValues {
            edit: Some(level),
            play: Some(level),
        };
        let named = args.edit.is_some() || args.play.is_some();
        let typed = parse_level(&args.action).ok().filter(|level| *level > 0);
        let (action, values) = match (args.action.as_str(), typed.or(args.level)) {
            ("max", None) => ("set", both(MAX_LEVEL)),
            ("auto", None) => ("set", both(0)),
            ("set", Some(level)) if !named => ("set", both(level)),
            (_, Some(level)) if typed.is_some() && args.level.is_none() => ("set", both(level)),
            (_, Some(_)) => bail!(
                "A level after the action goes with set alone: `rbx gfx 5` or `rbx gfx set 5` sets both, `rbx gfx set --play 5` one"
            ),
            (action, None) => (
                action,
                QualityValues {
                    edit: args.edit,
                    play: args.play,
                },
            ),
        };
        if (typed.is_some() || matches!(args.action.as_str(), "max" | "auto")) && named {
            bail!(
                "{} sets both levels itself; use set with --edit/--play for other values",
                args.action
            );
        }
        let request = Self {
            action: action.to_string(),
            restore_guard: args
                .restore_guard
                .as_deref()
                .map(serde_json::from_str)
                .transpose()?,
            player: args.player.clone(),
            values,
        };
        request.validate()?;
        Ok(request)
    }

    fn validate(&self) -> Result<()> {
        if !matches!(self.action.as_str(), "show" | "set" | "restore") {
            bail!("Render quality action must be show, set, max, auto or restore");
        }
        let mut count = 0;
        for (name, value) in [("edit", self.values.edit), ("play", self.values.play)] {
            if let Some(value) = value {
                if value > MAX_LEVEL {
                    bail!("--{name} must be a level from 1 to {MAX_LEVEL}, or auto");
                }
                count += 1;
            }
        }
        if (self.action == "set") != (count > 0) {
            bail!("Only set accepts --edit/--play; set needs at least one of them");
        }
        if self
            .player
            .as_ref()
            .is_some_and(|player| player.trim().is_empty() || player == "0")
        {
            bail!("Choose a play client name or a positive index");
        }
        Ok(())
    }
}

pub(crate) fn command(args: RenderQualityArgs) -> Result<()> {
    let request = QualityRequest::from_args(&args)?;
    let result = daemon_result(
        op::RENDER_QUALITY,
        None,
        serde_json::to_value(request)?,
        false,
        Some(&args.bridge),
    )?;
    print_json_output(&result, false)
}

// RenderSettings belong to a Studio process. A process that hosts several
// play clients cannot carry a per-client value.
fn verify_process_scope(clients: &[Value], runtime: &str, pid: u32) -> Result<()> {
    let shared = clients.iter().any(|entry| {
        entry["pid"].as_u64() == Some(u64::from(pid))
            && entry["runtimeId"].as_str() != Some(runtime)
            && entry["role"].as_str() == Some(BRIDGE_ROLE_PLAY_CLIENT)
    });
    if shared {
        bail!(
            "This Studio process hosts multiple play clients; render quality cannot be set per client in this layout"
        );
    }
    Ok(())
}

/// The inventory, with the process of each player.
fn clients(bridge: &BridgeServer) -> Result<Vec<Value>> {
    let mut clients = bridge.list_bridge_clients();
    for entry in &mut clients {
        if entry["role"].as_str() == Some(BRIDGE_ROLE_PLAY_CLIENT)
            && let Some(runtime) = entry["runtimeId"].as_str()
        {
            entry["pid"] = json!(bridge.studio_pid_for_runtime(BridgeTarget::Client, runtime)?);
        }
    }
    Ok(clients)
}

/// Says so where a player of an Edit window draws in a process of its own, which
/// no level of that window reaches.
fn apart(clients: &[Value], edit: &str, pid: u32) -> Option<String> {
    let player = clients.iter().find(|entry| {
        entry["role"] == BRIDGE_ROLE_PLAY_CLIENT
            && entry["launchEditRuntimeId"] == edit
            && entry["pid"] != pid
    })?;
    let name = player["playerName"].as_str().unwrap_or("the player");
    Some(format!(
        "this is the level of the Edit window; {name} draws in a process of its own and keeps its level: `rbx gfx set --play 8 -p 1` sets that, `rbx gfx -p 1` reads it"
    ))
}

/// The same for a chunk in Edit that sets a level itself.
pub(super) fn chunk_note(bridge: &BridgeServer, written: &str) -> Option<String> {
    static SETS: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"QualityLevel\s*=[^=]").expect("a valid pattern")
    });
    if !SETS.is_match(written) {
        return None;
    }
    let edit = bridge
        .runtime_pin_for_selector(BridgeTarget::Edit, None)
        .ok()?;
    let pid = (bridge.studio_pid_for_runtime(BridgeTarget::Edit, &edit.runtime_id)).ok()?;
    apart(&clients(bridge).ok()?, &edit.runtime_id, pid)
}

fn take_left(result: &mut Value) -> bool {
    let fields = result.as_object_mut();
    fields.is_some_and(|fields| fields.remove("left").is_some())
}

/// Ends the level that Studio saved and gives the levels there are then. Studio
/// looks at its level twice a second, and its next look can bring one back.
fn end_left(
    end: &mut dyn FnMut() -> Result<()>,
    ask: &mut dyn FnMut() -> Result<Value>,
    wait: &dyn Fn(Duration),
) -> Result<Value> {
    for _ in 0..3 {
        end()?;
        wait(STUDIO_LOOKS);
        let mut now = ask()?;
        if !take_left(&mut now) {
            return Ok(now["settings"].take());
        }
    }
    let mut now = ask()?;
    Ok(now["before"].take())
}

const STUDIO_LOOKS: Duration = Duration::from_millis(700);
const STILL_SAVED: &str = "Studio goes back to the level it saved, as only the end of its bar of devices makes that automatic: end a simulated network and device first (`rbx net reset`, `rbx dev off`), then `rbx gfx auto` again. A Studio without a window has no such bar";

pub(crate) fn result(
    parameters: &Value,
    bridge: &BridgeServer,
    wait_seconds: f64,
) -> Result<Value> {
    let mut parameters = parameters.clone();
    let object = parameters
        .as_object_mut()
        .context("Expected render quality options")?;
    object.remove("bridgeWaitSeconds");
    object.remove("bridgePorts");
    let request: QualityRequest = serde_json::from_value(parameters)?;
    request.validate()?;
    let client = request.player.is_some();
    let target = if client {
        BridgeTarget::Client
    } else {
        BridgeTarget::Edit
    };
    if let Some(player) = &request.player {
        wait_for_player_bridge(bridge, player, wait_seconds)?;
    } else {
        bridge.wait_for_target(wait_seconds, target)?;
    }
    let pin = bridge.runtime_pin_for_selector(target, request.player.as_deref())?;
    if let Some(guard) = &request.restore_guard
        && guard["runtimeId"] != pin.runtime_id
    {
        bail!("The graphics runtime changed. Check `rbx gfx show` in the original session");
    }
    let pid = bridge.studio_pid_for_runtime(target, &pin.runtime_id)?;
    if client {
        verify_process_scope(&clients(bridge)?, &pin.runtime_id, pid)?;
    }
    let mut result = bridge
        .call_for_selector_runtime_with_timeout(
            "renderQuality",
            json!({ "action": request.action, "values": request.values, "client": client,"guard":request.restore_guard }),
            target,
            request.player.as_deref(),
            Some(&pin.runtime_id),
            Some(Duration::from_secs(3)),
        )
        .context("Render quality failed")?;
    ensure_plugin_api_ok(&result)?;
    if take_left(&mut result) {
        let automatic = json!({ "action": "set", "values": { "play": 0 }, "client": false });
        let mut ask = || {
            let answer = bridge.call_for_selector_runtime_with_timeout(
                "renderQuality",
                automatic.clone(),
                target,
                None,
                Some(&pin.runtime_id),
                Some(Duration::from_secs(3)),
            )?;
            ensure_plugin_api_ok(&answer)?;
            Ok(answer)
        };
        if crate::studio::headless::of(pid).is_none() {
            let mut end = || device::restore(bridge, &pin.runtime_id);
            result["settings"] = end_left(&mut end, &mut ask, &thread::sleep)?;
        }
        if result["settings"]["game"] != 0 {
            result["note"] = json!(STILL_SAVED);
        }
    }
    result["pid"] = json!(pid);
    result["runtimeId"] = json!(pin.runtime_id);
    result["player"] = json!(request.player);
    if !client
        && request.action != "show"
        && let Some(note) = apart(&clients(bridge)?, &pin.runtime_id, pid)
    {
        result["note"] = json!(note);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::studio::automation::play_state_tests::data_model;
    use crate::studio::bridge::routing_tests::{edit_info, fixture, play_info};

    #[test]
    fn a_level_is_asked_of_a_window_that_is_still_coming_and_told_with_its_player() {
        let bridge = fixture();
        let answer = |asked: &Value| json!({ "ok": true, "client": asked["client"] });
        let pid = std::process::id();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(300));
                data_model(&bridge, edit_info("edit", 20), answer);
            });
            assert_eq!(
                result(&json!({ "action": "show" }), &bridge, 20.0).unwrap(),
                json!({ "ok": true, "client": false, "pid": pid, "runtimeId": "edit", "player": null })
            );
        });
        let ann = play_info("ann", "edit", BRIDGE_ROLE_PLAY_CLIENT, "Ann", 20);
        data_model(&bridge, ann, answer);
        let asked = json!({ "action": "set", "values": { "play": 5 }, "player": "Ann" });
        assert_eq!(
            result(&asked, &bridge, 1.0).unwrap(),
            json!({ "ok": true, "client": true, "pid": pid, "runtimeId": "ann", "player": "Ann" })
        );
    }

    #[test]
    fn a_graphics_level_is_one_to_twenty_one_or_automatic() {
        let read = |text: &str| parse_level(text).ok();
        assert_eq!(
            ["auto", " Automatic ", "1", "21"].map(read),
            [0, 0, 1, 21].map(Some)
        );
        assert_eq!(["0", "22", "-1", "high", ""].map(read), [None; 5]);
    }

    #[test]
    fn automatic_graphics_are_set_again_where_studio_goes_back() {
        for (returns, ended, play) in [(0, 1, 0), (1, 2, 0), (9, 3, 21)] {
            let (mut ends, mut asked) = (0, 0);
            let mut end = || {
                ends += 1;
                Ok(())
            };
            let mut ask = || {
                asked += 1;
                let settings = json!({ "play": 0 });
                Ok(match asked <= returns {
                    true => json!({ "settings": settings, "before": { "play": 21 }, "left": true }),
                    false => json!({ "settings": settings, "before": settings }),
                })
            };
            let now = end_left(&mut end, &mut ask, &|_| ()).unwrap();
            assert_eq!((now["play"].as_i64(), ends), (Some(play), ended));
        }
    }

    #[test]
    fn a_process_hosting_several_clients_cannot_take_a_per_client_value() {
        let clients = vec![
            json!({"pid":1,"role":"edit","runtimeId":"edit"}),
            json!({"pid":2,"role":"play-client","runtimeId":"one"}),
            json!({"pid":3,"role":"play-client","runtimeId":"two"}),
        ];
        assert!(verify_process_scope(&clients, "one", 2).is_ok());
        let mut shared = clients;
        shared.push(json!({"pid":2,"role":"play-client","runtimeId":"three"}));
        assert!(verify_process_scope(&shared, "one", 2).is_err());
    }

    #[test]
    fn a_level_of_edit_says_that_a_player_of_its_own_process_keeps_its() {
        let player = |pid: u32, edit: &str| json!({"pid": pid, "role": "play-client", "runtimeId": "one", "launchEditRuntimeId": edit, "playerName": "Player1"});
        let note = apart(&[player(2, "edit")], "edit", 1).unwrap();
        assert!(
            note.contains("Player1 draws in a process of its own"),
            "{note}"
        );
        assert_eq!(
            apart(&[player(1, "edit")], "edit", 1),
            None,
            "ordinary Play"
        );
        assert_eq!(apart(&[player(2, "other")], "edit", 1), None);
    }
}
