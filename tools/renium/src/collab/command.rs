use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::app::output::print_json_output;
use crate::automation::commands::daemon_result;
use crate::automation::op;
use crate::cli::{CollabAction, CollabArgs, CollabRelayAction};

const READY_WAIT: Duration = Duration::from_secs(20);

fn session_root(project: Option<&Path>) -> Result<PathBuf> {
    let root = match project {
        Some(path) => path.to_path_buf(),
        None => std::env::current_dir().context("Could not read the current directory")?,
    };
    std::fs::create_dir_all(&root)
        .with_context(|| format!("Could not create {}", root.display()))?;
    Ok(crate::system::files::strip_extended_prefix(
        std::fs::canonicalize(&root)?,
    ))
}

pub(crate) fn collab_command(args: CollabArgs, project: Option<&Path>) -> Result<()> {
    if let CollabAction::Relay { action } = &args.action {
        let result = match action {
            CollabRelayAction::Deploy => super::relay::deploy()?,
            CollabRelayAction::Set { url } => super::relay::set_default_relay(Some(url))?,
            CollabRelayAction::Clear => super::relay::set_default_relay(None)?,
            CollabRelayAction::Show => json!({ "relay": super::relay::default_relay() }),
        };
        return print_json_output(&result, false);
    }
    let explicit_root = match &args.action {
        CollabAction::Start { root, .. } | CollabAction::Join { root, .. } => root.clone(),
        _ => None,
    };
    let root = session_root(explicit_root.as_deref().or(project))?;
    let root_text = root.display().to_string();
    let invite_only = matches!(args.action, CollabAction::Invite);
    let (operation, parameters) = match args.action {
        CollabAction::Start {
            relay, local, name, ..
        } => (
            op::COLLAB_START,
            json!({ "root": root_text, "relay": relay, "tunnel": !local, "name": name }),
        ),
        CollabAction::Join { invite, name, .. } => (
            op::COLLAB_JOIN,
            json!({ "root": root_text, "invite": invite, "name": name }),
        ),
        CollabAction::Stop => (op::COLLAB_STOP, json!({ "root": root_text })),
        CollabAction::Status | CollabAction::Invite | CollabAction::Relay { .. } => {
            (op::COLLAB_STATUS, json!({ "root": root_text }))
        }
    };
    let is_new = matches!(operation, op::COLLAB_START | op::COLLAB_JOIN);
    let mut result = daemon_result(operation, Some(&root), parameters, false, None)?;
    // The answer says whether the files are there; a big project goes on
    // coming after it.
    let started = Instant::now();
    while is_new
        && result["running"] == true
        && result["ready"] == false
        && result["error"].is_null()
        && started.elapsed() < READY_WAIT
    {
        std::thread::sleep(Duration::from_millis(50));
        let parameters = json!({ "root": root.display().to_string() });
        result = daemon_result(op::COLLAB_STATUS, Some(&root), parameters, false, None)?;
    }
    if invite_only {
        let missing = match result["running"] == true {
            true => (result["error"].as_str()).unwrap_or("There is no invite at the moment"),
            false => "No collaboration session is running for this project",
        };
        let invite = result
            .get("invite")
            .and_then(Value::as_str)
            .context(missing.to_string())?;
        println!("{invite}");
        return Ok(());
    }
    print_json_output(&result, false)
}
