use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use serde_json::{Map, Value, json};

use crate::app;
use crate::automation::{commands::daemon_result, op};
use crate::cli::BridgeConnectionArgs;
use crate::studio::automation::network;
use crate::studio::performance::times_slower;

#[derive(Args)]
pub(crate) struct PerformanceArgs {
    #[command(subcommand)]
    command: PerformanceCommand,
}

#[derive(Args)]
pub(crate) struct PerformanceHolderArgs {
    #[arg(long)]
    pub(crate) pid: u32,
    #[arg(long)]
    pub(crate) identity: String,
    #[arg(long)]
    pub(crate) locator: String,
}

#[derive(Subcommand)]
enum PerformanceCommand {
    #[command(name = "ls", alias = "list", about = "List enforceable profiles")]
    List,
    #[command(name = "cal", alias = "calibrate", about = "Calibrate this computer")]
    Calibrate,
    #[command(
        name = "use",
        about = "Slow one player of a test, or every connected Studio, down"
    )]
    Use {
        #[arg(help = "Profile, as `rbx pf ls` names it; with -p also how many times slower: 4x")]
        name: String,
        #[command(flatten)]
        whom: PlayerArgs,
    },
    #[command(name = "show", alias = "status", about = "Show applied constraints")]
    Show {
        #[command(flatten)]
        whom: PlayerArgs,
    },
    #[command(
        name = "off",
        about = "Remove every performance constraint, or that of one player"
    )]
    Off {
        #[command(flatten)]
        whom: PlayerArgs,
    },
    #[command(name = "adv", alias = "advanced", about = "Apply exact constraints")]
    Advanced {
        #[arg(
            required = true,
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "KEY=VALUE",
            help = "cpu, cores, headroom, mem and prio; save=NAME keeps them as a profile"
        )]
        values: Vec<String>,
    },
}

#[derive(Args)]
struct PlayerArgs {
    #[arg(
        short,
        long,
        help = "One player of the running test, by name or number, on every system"
    )]
    player: Option<String>,
    #[command(flatten)]
    bridge: BridgeConnectionArgs,
}

pub(crate) fn run(args: PerformanceArgs) -> Result<()> {
    let slower = match &args.command {
        PerformanceCommand::Use { name, whom } if whom.player.is_some() => {
            Some((whom, Some(times_slower(name)?)))
        }
        PerformanceCommand::Off { whom } => Some((whom, Some(1.0))),
        PerformanceCommand::Show { whom } => Some((whom, None)),
        _ => None,
    };
    if let Some((whom, slower)) = slower
        && let Some(player) = &whom.player
    {
        return network::processor(player, slower, &whom.bridge);
    }
    let parameters = match args.command {
        PerformanceCommand::List => json!({ "action": "list" }),
        PerformanceCommand::Calibrate => json!({ "action": "calibrate" }),
        PerformanceCommand::Use { name, .. } => json!({ "action": "use", "name": name }),
        PerformanceCommand::Show { .. } => json!({ "action": "show" }),
        PerformanceCommand::Off { .. } => json!({ "action": "off" }),
        PerformanceCommand::Advanced { values } => {
            let mut parameters =
                Map::from_iter([("action".to_string(), Value::String("advanced".to_string()))]);
            for value in values {
                let (key, value) = value
                    .split_once('=')
                    .with_context(|| format!("Expected key=value, got '{value}'"))?;
                let key = key.trim().to_ascii_lowercase();
                if key.is_empty() || value.trim().is_empty() {
                    bail!("Expected non-empty key=value");
                }
                if !matches!(
                    key.as_str(),
                    "cpu" | "cores" | "headroom" | "mem" | "prio" | "save" | "risk"
                ) {
                    bail!("Unknown advanced setting '{key}'");
                }
                if parameters
                    .insert(key.clone(), Value::String(value.trim().to_string()))
                    .is_some()
                {
                    bail!("Advanced setting '{key}' was provided twice");
                }
            }
            Value::Object(parameters)
        }
    };
    let result = daemon_result(op::PERFORMANCE_PROFILE, None, parameters, false, None)?;
    let mut result = result;
    app::output::strip_empty(&mut result);
    app::output::print_json_output(&result, false)
}
