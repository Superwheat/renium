use std::ffi::OsString;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::parser::ValueSource;
use serde_json::{Map, Value};

use crate::cli::{BridgeConnectionArgs, Cli, Commands};
use crate::project::config;

pub(crate) fn apply_merged(cli: &mut Cli, matches: &clap::ArgMatches) -> Result<()> {
    if matches!(
        &cli.command,
        Commands::Config(_)
            | Commands::Doctor(_)
            | Commands::UpdateHelper(_)
            | Commands::Plugin(_)
            | Commands::External(_)
            | Commands::Help(_)
    ) {
        return Ok(());
    }
    let command_root = active_command_path(matches, "project")
        .or_else(|| active_command_path(matches, "project_root"))
        .or_else(|| active_command_path(matches, "root"));
    let root = match cli.project.as_deref().or(command_root.as_deref()) {
        Some(project) if project.is_dir() => project.to_path_buf(),
        Some(project) => match project.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        },
        None => PathBuf::from("."),
    };
    let config = config::load_merged_config(&root)?;
    let object = config
        .as_object()
        .context("Merged Renium configuration must be an object")?;
    let uses_default = |id: &str| {
        matches!(
            matches.value_source(id),
            None | Some(ValueSource::DefaultValue)
        )
    };
    if uses_default("log_level")
        && let Some(value) = object.get("logLevel").and_then(Value::as_str)
    {
        cli.log_level = value.to_string();
    }
    if uses_default("color")
        && let Some(value) = object.get("color").and_then(Value::as_str)
    {
        cli.color = value.to_string();
    }
    if uses_default("output_mode")
        && let Some(value) = object.get("outputMode").and_then(Value::as_str)
    {
        cli.output_mode = value.to_string();
    }
    if uses_default("yes")
        && let Some(value) = object.get("yes").and_then(Value::as_bool)
    {
        cli.yes = value;
    }
    if uses_default("backtrace")
        && let Some(value) = object.get("backtrace").and_then(Value::as_bool)
    {
        cli.backtrace = value;
    }
    if uses_default("headless")
        && let Some(value) = object.get("studioHeadless").and_then(Value::as_bool)
    {
        cli.headless = Some(value);
    }
    crate::app::context::set_persistent_place_selector(
        std::env::var("RENIUM_PLACE")
            .ok()
            .filter(|value| !value.is_empty())
            .or_else(|| {
                object
                    .get("place")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            }),
    );
    if let Some(place) = stored_unless_explicit(
        cli.place.as_deref(),
        std::env::var_os("RENIUM_PLACE"),
        object.get("place"),
    ) {
        cli.place = Some(place);
    }
    if let Some(daemon) = stored_unless_explicit(
        cli.daemon.as_deref(),
        std::env::var_os("RENIUM_DAEMON_NAME"),
        object.get("daemon"),
    ) {
        cli.daemon = Some(daemon);
    }
    apply_command(&mut cli.command, matches, object)
}

/// The stored value of a setting that a flag or an environment variable can
/// also give (`--place` and RENIUM_PLACE, `--daemon` and RENIUM_DAEMON_NAME).
/// Either of those is the choice for this run, so the stored value applies
/// only when both are absent.
fn stored_unless_explicit(
    flag: Option<&str>,
    variable: Option<OsString>,
    stored: Option<&Value>,
) -> Option<String> {
    if flag.is_some() || variable.is_some_and(|value| !value.is_empty()) {
        return None;
    }
    stored.and_then(Value::as_str).map(str::to_string)
}

#[test]
fn the_environment_goes_before_what_is_stored_and_a_flag_before_both() {
    let stored = Value::from("stored");
    let chosen = |flag, variable: Option<&str>| {
        stored_unless_explicit(flag, variable.map(Into::into), Some(&stored))
    };
    assert_eq!(chosen(None, None).as_deref(), Some("stored"));
    assert_eq!(chosen(None, Some("")).as_deref(), Some("stored"));
    assert_eq!(chosen(None, Some("work")), None);
    assert_eq!(chosen(Some("flag"), None), None);
}

#[test]
fn the_settings_of_a_project_stand_for_options_that_were_not_given() {
    use clap::{CommandFactory as _, FromArgMatches as _};
    let read = |line: &str, settings: Value| {
        let words = ["rbx"].into_iter().chain(line.split(' '));
        let matches = Cli::command().try_get_matches_from(words).unwrap();
        let mut command = Cli::from_arg_matches(&matches).unwrap().command;
        apply_command(&mut command, &matches, settings.as_object().unwrap()).unwrap();
        command
    };
    let settings = || {
        serde_json::json!({
            "projectRoot": "game", "services": ["Workspace", "Lighting"], "bridgePorts": "9001",
            "verifyEditorPushSources": true,
            "liveSync": {
                "initialSyncPriority": "verify", "initialConflictPreference": "studio",
                "overridePackages": true,
            },
        })
    };
    for (line, root, services) in [
        ("pl", "game", "Workspace,Lighting"),
        ("pl -r other --services Teams", "other", "Teams"),
    ] {
        let Commands::Pull(args) = read(line, settings()) else {
            unreachable!()
        };
        assert_eq!(args.project_root, PathBuf::from(root), "{line}");
        assert_eq!(args.services.join(","), services, "{line}");
        assert_eq!(args.bridge.ports, "9001", "{line}");
    }
    for (line, side) in [
        ("lon", "studio"),
        ("lon --initial-conflict-preference editor", "editor"),
    ] {
        let Commands::LiveStart(args) = read(line, settings()) else {
            unreachable!()
        };
        assert_eq!(args.initial_sync_priority.as_deref(), Some("verify"));
        assert_eq!(args.initial_conflict_preference.as_deref(), Some(side));
    }
    let Commands::PushEditorChanges(args) = read("ps", settings()) else {
        unreachable!()
    };
    assert!(args.verify_sources && args.override_packages);
}

/// The folder the command line names as the project.
pub(crate) fn named_root(matches: &clap::ArgMatches) -> Option<PathBuf> {
    ["project_root", "root"]
        .into_iter()
        .filter(|id| !command_value_uses_default(matches, id))
        .find_map(|id| active_command_path(matches, id))
        .map(|root| crate::system::files::place_file_path(&root))
}

/// Every value the command line gives the command itself.
pub(crate) fn command_values(matches: &clap::ArgMatches) -> Vec<String> {
    let mut command = matches;
    while let Some((_, child)) = command.subcommand() {
        command = child;
    }
    let given = command.ids().map(|id| id.as_str());
    let given = given.filter(|id| command.value_source(id) == Some(ValueSource::CommandLine));
    given
        .filter_map(|id| command.try_get_raw(id).ok()?)
        .flatten()
        .map(|value| value.to_string_lossy().into_owned())
        .collect()
}

fn active_command_path(matches: &clap::ArgMatches, id: &str) -> Option<PathBuf> {
    let mut current = matches;
    loop {
        if current.try_contains_id(id).ok() == Some(true)
            && let Ok(Some(path)) = current.try_get_one::<PathBuf>(id)
        {
            return Some(path.clone());
        }
        let (_, child) = current.subcommand()?;
        current = child;
    }
}

fn command_value_uses_default(matches: &clap::ArgMatches, id: &str) -> bool {
    let mut current = matches;
    loop {
        if current.try_contains_id(id).ok() == Some(true) {
            return matches!(
                current.value_source(id),
                None | Some(ValueSource::DefaultValue)
            );
        }
        let Some((_, child)) = current.subcommand() else {
            return true;
        };
        current = child;
    }
}

fn configured_services(object: &Map<String, Value>) -> Option<Vec<String>> {
    let services = object.get("services")?.as_array()?.iter();
    Some(
        services
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
    )
}

fn apply_default<T>(matches: &clap::ArgMatches, id: &str, target: &mut T, value: Option<T>) {
    if command_value_uses_default(matches, id)
        && let Some(value) = value
    {
        *target = value;
    }
}

fn apply_default_path(
    matches: &clap::ArgMatches,
    id: &str,
    target: &mut PathBuf,
    object: &Map<String, Value>,
    key: &str,
) {
    let value = object.get(key).and_then(Value::as_str).map(PathBuf::from);
    apply_default(matches, id, target, value);
}

fn apply_default_services(
    matches: &clap::ArgMatches,
    target: &mut Vec<String>,
    object: &Map<String, Value>,
) {
    apply_default(matches, "services", target, configured_services(object));
}

fn apply_live_sync_defaults(
    matches: &clap::ArgMatches,
    object: &Map<String, Value>,
    initial_sync_priority: &mut Option<String>,
    initial_conflict_preference: &mut Option<String>,
) {
    let live = object.get("liveSync").and_then(Value::as_object);
    let configured = |key: &str| {
        live.and_then(|live| live.get(key))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    apply_default(
        matches,
        "initial_sync_priority",
        initial_sync_priority,
        configured("initialSyncPriority").map(Some),
    );
    apply_default(
        matches,
        "initial_conflict_preference",
        initial_conflict_preference,
        configured("initialConflictPreference").map(Some),
    );
}

fn apply_bridge(
    matches: &clap::ArgMatches,
    object: &Map<String, Value>,
    bridge: &mut BridgeConnectionArgs,
) {
    apply_default(
        matches,
        "bridge_wait_seconds",
        &mut bridge.wait_seconds,
        object.get("bridgeWaitSeconds").and_then(Value::as_f64),
    );
    apply_default(
        matches,
        "bridge_ports",
        &mut bridge.ports,
        object
            .get("bridgePorts")
            .and_then(Value::as_str)
            .map(str::to_owned),
    );
}

fn apply_command(
    command: &mut Commands,
    matches: &clap::ArgMatches,
    object: &Map<String, Value>,
) -> Result<()> {
    match command {
        Commands::Pull(args) => {
            apply_default_path(
                matches,
                "project_root",
                &mut args.project_root,
                object,
                "projectRoot",
            );
            apply_default_services(matches, &mut args.services, object);
            apply_bridge(matches, object, &mut args.bridge);
        }
        Commands::BridgeDaemon(args) => apply_bridge(matches, object, &mut args.bridge),
        Commands::StudioChangeState(super::StudioChangeStateArgs { start: args, .. })
        | Commands::LiveStart(args) => {
            apply_live_sync_defaults(
                matches,
                object,
                &mut args.initial_sync_priority,
                &mut args.initial_conflict_preference,
            );
            apply_bridge(matches, object, &mut args.bridge);
        }
        Commands::LiveStatus(args) => {
            apply_live_sync_defaults(
                matches,
                object,
                &mut args.initial_sync_priority,
                &mut args.initial_conflict_preference,
            );
            apply_bridge(matches, object, &mut args.bridge);
        }
        Commands::LiveStop(args)
        | Commands::RetryPending(args)
        | Commands::DiscardPending(args) => {
            apply_bridge(matches, object, &mut args.bridge);
        }
        Commands::PushEditorChanges(args) => {
            apply_default_path(
                matches,
                "project_root",
                &mut args.project.project_root,
                object,
                "projectRoot",
            );
            apply_default(
                matches,
                "verify_sources",
                &mut args.verify_sources,
                object
                    .get("verifyEditorPushSources")
                    .and_then(Value::as_bool),
            );
            apply_default(
                matches,
                "override_packages",
                &mut args.override_packages,
                object
                    .get("liveSync")
                    .and_then(Value::as_object)
                    .and_then(|live| live.get("overridePackages"))
                    .and_then(Value::as_bool),
            );
            apply_bridge(matches, object, &mut args.bridge);
        }
        Commands::ExplorerDaemon(args) => {
            apply_default_path(
                matches,
                "project_root",
                &mut args.project.project_root,
                object,
                "projectRoot",
            );
            apply_default_services(matches, &mut args.services, object);
        }
        _ => {}
    }
    Ok(())
}
