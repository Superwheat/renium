//! An edit of the interface, carried into the Play that runs, so that its look
//! can be judged there without another start.
use std::collections::BTreeSet;
use std::time::Duration;

use serde_json::{Value, json};

use crate::editor::types::EditedValues;
use crate::studio::bridge::{BridgeServer, BridgeTarget};

const PATIENCE: Duration = Duration::from_secs(5);

/// Gives the values that `edited` names in StarterGui of the Edit window
/// `edit` to the windows of its Play, and tells what these show of them.
/// `adds` says that the push added instances as well.
pub(crate) fn show(
    bridge: &BridgeServer,
    edit: &str,
    edited: &[EditedValues],
    adds: bool,
) -> Option<String> {
    let call = |method: &str, params: Value, target: BridgeTarget, runtime: &str| {
        let patience = Some(PATIENCE);
        bridge.call_for_runtime_with_timeout(method, params, target, runtime, patience)
    };
    let clients = bridge.play_runtimes(BridgeTarget::Client, Some(edit));
    if clients.is_empty() {
        return None;
    }
    let named = json!({ "edited": edited });
    let read = call("editedInterface", named, BridgeTarget::Edit, edit).ok()?;
    let given = json!({ "edits": read["edits"] });
    let shown = clients
        .iter()
        .filter_map(|client| {
            let shows = "showEditedInterface";
            call(shows, given.clone(), BridgeTarget::Client, &client.id).ok()
        })
        .collect::<Vec<_>>();
    // Its values reach the clients, which tell by the ones before what a
    // script has changed: so the server comes last.
    for server in bridge.play_runtimes(BridgeTarget::Server, Some(edit)) {
        let shows = "showEditedInterface";
        let _ = call(shows, given.clone(), BridgeTarget::Server, &server.id);
    }
    told(&read, &shown, adds)
}

fn told(read: &Value, shown: &[Value], adds: bool) -> Option<String> {
    let names = |of: &[Value], key: &str| {
        let lists = of.iter().filter_map(|answer| answer[key].as_array());
        let names = lists.flatten().filter_map(Value::as_str);
        names.map(str::to_string).collect::<BTreeSet<_>>()
    };
    let list = |names: BTreeSet<String>| names.into_iter().collect::<Vec<_>>().join(", ");
    let mut parts = Vec::new();
    if shown
        .iter()
        .any(|answer| answer["shown"].as_u64() > Some(0))
    {
        let clones = names(shown, "clones");
        parts.push(match clones.is_empty() {
            true => "the running Play shows it too".to_string(),
            false => format!(
                "the running Play shows it too, with the clones its scripts made ({})",
                list(clones)
            ),
        });
    }
    let kept = names(shown, "kept");
    if !kept.is_empty() {
        parts.push(format!("a script there has changed {}", list(kept)));
    }
    let mut later = names(std::slice::from_ref(read), "later");
    later.extend(names(shown, "missing"));
    if adds {
        later.insert("what was added".into());
    }
    if !later.is_empty() {
        parts.push(format!("only the next start has {}", list(later)));
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_tells_what_the_running_play_shows_of_an_edit() {
        let read = json!({ "later": [] });
        let shows = |shown: u32, clones: Value, kept: Value, missing: Value| json!({ "shown": shown, "clones": clones, "kept": kept, "missing": missing });
        for (read, shown, adds, expected) in [
            (&read, vec![], false, None),
            (
                &read,
                vec![
                    shows(1, json!([]), json!([]), json!([])),
                    shows(0, json!([]), json!([]), json!([])),
                ],
                false,
                Some("the running Play shows it too"),
            ),
            (
                &read,
                vec![shows(
                    9,
                    json!(["8 of Trade.Slot.Name"]),
                    json!(["Trade.Size"]),
                    json!([]),
                )],
                false,
                Some(
                    "the running Play shows it too, with the clones its scripts made (8 of Trade.Slot.Name); a script there has changed Trade.Size",
                ),
            ),
            (
                &json!({ "later": ["Trade.Name"] }),
                vec![shows(0, json!([]), json!([]), json!(["Trade.Tip"]))],
                true,
                Some("only the next start has Trade.Name, Trade.Tip, what was added"),
            ),
        ] {
            assert_eq!(told(read, &shown, adds).as_deref(), expected);
        }
    }
}
