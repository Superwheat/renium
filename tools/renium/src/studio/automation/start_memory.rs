//! What a start takes over from earlier ones: the parts of the last start
//! that `rbx play -r` repeats, and the condition every start of the project
//! waits for.
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::network::Preset;
use super::{play_names, validate_luau_syntax};
use crate::cli::StartStopPlayArgs;
use crate::system::files::{atomic_write_file, write_bytes_if_changed};

/// The project's start condition, below a place's root: committed with the
/// project and outside every folder that is synced to Studio.
pub(crate) const START_CONDITION_FILE: &str = "RENIUM/start.luau";
pub(crate) const DEFAULT_UNTIL_SECONDS: f64 = 120.0;

/// The root of the place the command works on.
pub(super) fn place_root() -> Option<PathBuf> {
    crate::project::config::try_resolve_project_path(
        crate::app::context::project_override().as_deref(),
        None,
    )
    .ok()??
    .parent()
    .map(Path::to_path_buf)
}

/// The kept condition as it is typed: the file is a chunk, so an expression
/// stands behind a `return` there, and paths that are no Luau in a string.
pub(crate) fn start_condition(root: &Path) -> Option<String> {
    let text = fs::read_to_string(root.join(START_CONDITION_FILE)).ok()?;
    let text = text.trim();
    let returned = text.strip_prefix("return ");
    if let Some(paths) = returned.and_then(|rest| serde_json::from_str(rest).ok()) {
        return Some(paths);
    }
    let condition = returned
        .filter(|rest| validate_luau_syntax(&format!("return ({rest}\n)")).is_ok())
        .unwrap_or(text);
    (!condition.is_empty()).then(|| condition.to_string())
}

pub(super) fn keep_start_condition(root: &Path, condition: &str) -> Result<()> {
    let condition = condition.trim();
    let returned = format!("return {condition}");
    let chunk = if validate_luau_syntax(condition).is_ok() {
        condition.to_string()
    } else if validate_luau_syntax(&returned).is_ok() {
        returned
    } else {
        format!("return {}", serde_json::to_string(condition)?)
    };
    write_bytes_if_changed(
        &root.join(START_CONDITION_FILE),
        format!("{chunk}\n").as_bytes(),
    )
}

/// Luau in a line of a reply or the map.
pub(crate) fn one_line(source: &str) -> String {
    let mut line = source.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((cut, _)) = line.char_indices().nth(80) {
        line.truncate(cut);
        line.push_str("...");
    }
    line
}

/// The parts of the last start, kept in `.renium/last-start.json`. The daemon
/// keeps its players, mode and saves, and a stop answers with the device.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(default)]
pub(super) struct LastStart {
    until: Option<String>,
    client_until: Option<String>,
    until_console: Option<String>,
    until_timeout: Option<f64>,
    fixture: Option<PathBuf>,
    setup: Option<String>,
    teardown: Option<String>,
    at: Option<String>,
    net: Option<Preset>,
    pf: Option<f64>,
    device: Option<String>,
    orientation: Option<String>,
    scaling_mode: Option<String>,
}

fn last_start_path(root: &Path) -> PathBuf {
    root.join(".renium").join("last-start.json")
}

impl LastStart {
    pub(super) fn of(args: &StartStopPlayArgs) -> Self {
        Self {
            until: args.until.clone(),
            client_until: args.client_until.clone(),
            until_console: args.until_console.clone(),
            until_timeout: Some(args.until_timeout),
            fixture: args
                .fixture
                .fixture
                .as_ref()
                .map(|file| std::path::absolute(file).unwrap_or_else(|_| file.clone())),
            setup: args.fixture.setup.clone(),
            teardown: args.fixture.teardown.clone(),
            at: args.at.clone(),
            net: args.net,
            pf: args.pf,
            device: args.device.clone(),
            orientation: args.orientation.clone(),
            scaling_mode: args.scaling_mode.clone(),
        }
    }

    pub(super) fn read(root: &Path) -> Self {
        fs::read(last_start_path(root))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub(super) fn save(&self, root: &Path) -> Result<()> {
        if *self == Self::read(root) {
            return Ok(());
        }
        crate::project::version_control::ensure_renium_local_state_ignored(root)?;
        atomic_write_file(&last_start_path(root), &serde_json::to_vec_pretty(self)?)
    }

    /// Without the Luau that asks for a player the restart leaves out, and a
    /// line that names it.
    fn for_players(&self, players: Option<u32>) -> (Self, Option<String>) {
        let mut last = self.clone();
        let players = players.unwrap_or(u32::MAX);
        let mut left = Vec::new();
        for (flag, part) in [
            ("until", &mut last.until),
            ("client-until", &mut last.client_until),
            ("setup", &mut last.setup),
            ("teardown", &mut last.teardown),
        ] {
            let missing = part
                .as_deref()
                .and_then(|luau| play_names::numbered_players(luau).max())
                .filter(|number| *number > players);
            if let Some(number) = missing
                && let Some(luau) = part.take()
            {
                left.push(format!("--{flag} {} (no p{number})", one_line(&luau)));
            }
        }
        let said = (!left.is_empty()).then(|| format!("left out: {}", left.join(" ")));
        (last, said)
    }

    /// Fills the parts `args` leaves open, each as a whole, and names them.
    pub(super) fn repeat_in(&self, args: &mut StartStopPlayArgs) -> Option<String> {
        let (last, left) = self.for_players(args.players);
        let repeated = last.fill(args);
        let said = [repeated, left].into_iter().flatten().collect::<Vec<_>>();
        (!said.is_empty()).then(|| said.join("; "))
    }

    fn fill(&self, args: &mut StartStopPlayArgs) -> Option<String> {
        let mut named = Vec::new();
        let mut name = |flag: &str, value: Option<String>| {
            if let Some(value) = value {
                named.push(format!("--{flag} {}", one_line(&value)));
            }
        };
        if args.until.is_none() && args.client_until.is_none() && args.until_console.is_none() {
            args.until.clone_from(&self.until);
            args.client_until.clone_from(&self.client_until);
            args.until_console.clone_from(&self.until_console);
            if args.until_timeout == DEFAULT_UNTIL_SECONDS {
                args.until_timeout = self.until_timeout.unwrap_or(DEFAULT_UNTIL_SECONDS);
            }
            name("until", self.until.clone());
            name("client-until", self.client_until.clone());
            name("until-console", self.until_console.clone());
        }
        let own = &mut args.fixture;
        if own.fixture.is_none() && own.setup.is_none() && own.teardown.is_none() {
            own.fixture.clone_from(&self.fixture);
            own.setup.clone_from(&self.setup);
            own.teardown.clone_from(&self.teardown);
            name(
                "fixture",
                self.fixture.as_ref().map(|file| file.display().to_string()),
            );
            name("setup", self.setup.clone());
            name("teardown", self.teardown.clone());
        }
        if args.at.is_none() {
            args.at.clone_from(&self.at);
            name("at", self.at.clone());
        }
        if args.net.is_none() {
            args.net = self.net;
            name("net", self.net.map(|net| net.name().to_string()));
        }
        if args.pf.is_none() {
            args.pf = self.pf;
            name("pf", self.pf.map(|times| format!("{times}x")));
        }
        (!named.is_empty()).then(|| format!("{} (--plain starts without)", named.join(" ")))
    }

    /// The device part, for a restart that found no session to take it from.
    pub(super) fn give_device(&self, parameters: &mut Value) {
        parameters["device"] = serde_json::json!(self.device);
        parameters["orientation"] = serde_json::json!(self.orientation);
        parameters["scalingMode"] = serde_json::json!(self.scaling_mode);
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    fn play(line: &[&str]) -> StartStopPlayArgs {
        StartStopPlayArgs::try_parse_from(line).unwrap()
    }

    #[test]
    fn a_restart_repeats_each_part_that_is_not_given_anew() {
        let root = crate::tests::support::temp_dir("last-start");
        let first = play(&[
            "play",
            "-s",
            "--until",
            "workspace.Ready",
            "-t",
            "30",
            "--setup",
            "shared.x = 1",
            "--at",
            "Workspace.Shop",
            "--net",
            "high",
            "--pf",
            "galaxy-a14",
            "--device",
            "iPhone 7",
        ]);
        LastStart::of(&first).save(&root).unwrap();

        let mut plain = play(&["play", "-r"]);
        let said = LastStart::read(&root).repeat_in(&mut plain).unwrap();
        assert_eq!(plain.until.as_deref(), Some("workspace.Ready"));
        assert_eq!(plain.until_timeout, 30.0);
        assert_eq!(plain.fixture.setup.as_deref(), Some("shared.x = 1"));
        assert_eq!(plain.at.as_deref(), Some("Workspace.Shop"));
        assert_eq!(plain.net, Some(Preset::High));
        assert_eq!(
            said,
            "--until workspace.Ready --setup shared.x = 1 --at Workspace.Shop --net high --pf 8.3x (--plain starts without)"
        );
        assert_eq!(plain.pf, Some(8.3));
        let mut parameters = serde_json::json!({});
        LastStart::read(&root).give_device(&mut parameters);
        assert_eq!(parameters["device"], "iPhone 7");

        let mut changed = play(&[
            "play",
            "-r",
            "--until-console",
            "go",
            "--at",
            "0,5,0",
            "--net",
            "off",
        ]);
        LastStart::read(&root).repeat_in(&mut changed).unwrap();
        assert_eq!(
            (changed.until, changed.until_console.as_deref()),
            (None, Some("go"))
        );
        assert_eq!(changed.at.as_deref(), Some("0,5,0"));
        assert_eq!(changed.net, Some(Preset::Off));
        assert_eq!(changed.fixture.setup.as_deref(), Some("shared.x = 1"));

        LastStart::of(&play(&[
            "play",
            "-s",
            "-p",
            "2",
            "--until",
            "DataService.get(p1) and DataService.get(p2)",
            "--setup",
            "stand(p1, workspace.Shop)",
        ]))
        .save(&root)
        .unwrap();
        for (players, until, said) in [
            (
                "1",
                None,
                "--setup stand(p1, workspace.Shop) (--plain starts without); left out: --until DataService.get(p1) and DataService.get(p2) (no p2)",
            ),
            (
                "2",
                Some("DataService.get(p1) and DataService.get(p2)"),
                "--until DataService.get(p1) and DataService.get(p2) --setup stand(p1, workspace.Shop) (--plain starts without)",
            ),
        ] {
            let mut again = play(&["play", "-r", "-p", players]);
            let repeated = LastStart::read(&root).repeat_in(&mut again);
            assert_eq!(repeated.as_deref(), Some(said));
            assert_eq!(again.until.as_deref(), until);
        }

        LastStart::of(&play(&["play", "-s"])).save(&root).unwrap();
        let mut nothing = play(&["play", "-r"]);
        assert_eq!(LastStart::read(&root).repeat_in(&mut nothing), None);
    }

    #[test]
    fn a_start_condition_is_kept_as_a_file_an_agent_can_edit_or_delete() {
        let root = crate::tests::support::temp_dir("start-condition");
        assert_eq!(start_condition(&root), None);
        keep_start_condition(&root, "workspace.Ready ").unwrap();
        assert_eq!(
            fs::read_to_string(root.join(START_CONDITION_FILE)).unwrap(),
            "return workspace.Ready\n",
            "rbx ck reads it as a script"
        );
        assert_eq!(start_condition(&root).as_deref(), Some("workspace.Ready"));
        for chunk in [
            "local round = shared.Round\nreturn round ~= nil",
            "return shared.A, 1",
            "shared.isReady()",
            "not Main.Loading",
            "me@Loaded and Main.Shop.Text~='a \"b\"'|Main.Menu",
        ] {
            keep_start_condition(&root, chunk).unwrap();
            assert_eq!(start_condition(&root).as_deref(), Some(chunk));
            assert!(
                validate_luau_syntax(&fs::read_to_string(root.join(START_CONDITION_FILE)).unwrap())
                    .is_ok()
            );
        }
        fs::write(root.join(START_CONDITION_FILE), "\n").unwrap();
        assert_eq!(start_condition(&root), None);
    }
}
