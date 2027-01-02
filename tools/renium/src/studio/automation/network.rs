use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::{Arc, Mutex, Weak};

use super::*;
use crate::app::setup::studio_settings_file;
use crate::system::LockRecover;
use crate::system::files::write_utf8_file;
use clap::{Args, ValueEnum};
use serde::{Deserialize, Serialize};

#[derive(Args)]
pub(crate) struct NetworkArgs {
    #[arg(default_value = "show", value_parser = ["show", "watch", "set", "reset", "restore", "presets"])]
    pub(crate) action: String,
    #[arg(
        short,
        long,
        help = "One play client by name or number, needed during Play; without it set and reset are for every client of every later test"
    )]
    player: Option<String>,
    #[arg(
        long,
        value_enum,
        help = "Starting template for set; explicit values override the template"
    )]
    preset: Option<Preset>,
    #[command(flatten)]
    values: NetworkValues,
    #[command(flatten)]
    bridge: BridgeConnectionArgs,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Preset {
    Off,
    Normal,
    Mid,
    High,
    Poor,
    Mobile,
    Slow,
}

impl Preset {
    const NAMED: [Self; 6] = [
        Self::Normal,
        Self::Mid,
        Self::High,
        Self::Poor,
        Self::Mobile,
        Self::Slow,
    ];

    /// Megabits a second to and from a player, where they are few.
    pub(super) fn rates(self) -> Option<(f64, f64)> {
        match self {
            Self::Mobile => Some((5.0, 1.5)),
            Self::Slow => Some((1.0, 0.4)),
            _ => None,
        }
    }

    pub(super) fn values(self) -> NetworkValues {
        let (delay, jitter, loss) = match self {
            Self::Off => (0.0, 0.0, 0.0),
            Self::Normal => (15.0, 2.0, 0.0),
            Self::Mid => (50.0, 10.0, 0.05),
            Self::High => (100.0, 15.0, 0.1),
            Self::Poor | Self::Slow => (100.0, 30.0, 0.5),
            Self::Mobile => (40.0, 15.0, 0.1),
        };
        NetworkValues {
            in_delay: Some(delay),
            out_delay: Some(delay),
            in_jitter: Some(jitter),
            out_jitter: Some(jitter),
            in_loss: Some(loss),
            out_loss: Some(loss),
            in_rate: Some(self.rates().map_or(0.0, |(rate, _)| rate)),
            out_rate: Some(self.rates().map_or(0.0, |(_, rate)| rate)),
            slower: None,
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Normal => "normal",
            Self::Mid => "mid",
            Self::High => "high",
            Self::Poor => "poor",
            Self::Mobile => "mobile",
            Self::Slow => "slow",
        }
    }
}

/// What every player of a test has from its join on.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Every {
    pub(super) net: Option<Preset>,
    /// How many times slower it works.
    pub(super) slower: Option<f64>,
}

impl Every {
    pub(super) fn of(args: &crate::cli::StartStopPlayArgs) -> Self {
        Self {
            net: args.net,
            slower: args.pf.filter(|times| *times > 1.0),
        }
    }

    pub(super) fn rates(self) -> Option<(f64, f64)> {
        self.net?.rates()
    }

    /// Whether the player cannot be in the process of its server.
    pub(super) fn needs_own_process(self) -> bool {
        self.rates().is_some() || self.slower.is_some()
    }

    fn settings(self) -> Option<Value> {
        let given = self != Self::default();
        given.then(|| {
            json!(NetworkValues {
                slower: self.slower,
                ..self.net.map(Preset::values).unwrap_or_default()
            })
        })
    }
}

/// How many times slower a player works, as `--pf` names it.
pub(crate) fn slower_argument(text: &str) -> Result<f64> {
    if text.eq_ignore_ascii_case("off") {
        return Ok(1.0);
    }
    let times = crate::studio::performance::times_slower(text)?;
    check_slower(times)?;
    Ok(times)
}

fn check_slower(times: f64) -> Result<()> {
    if !(1.0..=MOST_SLOWER).contains(&times) {
        bail!("A player works 1 to {MOST_SLOWER} times slower");
    }
    Ok(())
}

fn show_summary(result: &Value) -> Value {
    let settings = result.get("settings").cloned().unwrap_or_else(|| json!({}));
    let differs = |value: Option<&Value>, expected: f64| {
        value
            .and_then(Value::as_f64)
            .is_none_or(|value| (value - expected).abs() > 0.0001)
    };
    let line = |name: &str| settings[name].as_f64().map_or(json!(0), Value::from);
    let settings = {
        let mut whole = settings.clone();
        for name in ["inRate", "outRate"] {
            whole[name] = line(name);
        }
        whole
    };
    let active = settings.as_object().is_some_and(|values| {
        (values.iter()).any(|(name, value)| name != "slower" && differs(Some(value), 0.0))
    });
    let preset = Preset::NAMED.into_iter().find(|preset| {
        serde_json::to_value(preset.values())
            .ok()
            .and_then(|values| values.as_object().cloned())
            .is_some_and(|values| {
                values.iter().all(|(key, expected)| {
                    !differs(settings.get(key), expected.as_f64().unwrap_or(f64::NAN))
                })
            })
    });
    let mut summary = json!({"settings": result["settings"], "active": active, "preset": preset});
    if result["line"].is_object() {
        summary["line"] = result["line"].clone();
    }
    summary
}

/// Whether a player's settings give it a slower connection or processor.
pub(super) fn slows(settings: &Value) -> bool {
    show_summary(&json!({ "settings": settings }))["active"] == true
        || (settings["slower"].as_f64()).is_some_and(|times| times > 1.0)
}

#[derive(Args, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct NetworkValues {
    #[arg(long, help = "Server-to-client minimum delay, 0–1000 ms")]
    #[serde(skip_serializing_if = "Option::is_none")]
    in_delay: Option<f64>,
    #[arg(long, help = "Client-to-server minimum delay, 0–1000 ms")]
    #[serde(skip_serializing_if = "Option::is_none")]
    out_delay: Option<f64>,
    #[arg(long, help = "Server-to-client jitter, 0–1000 ms")]
    #[serde(skip_serializing_if = "Option::is_none")]
    in_jitter: Option<f64>,
    #[arg(long, help = "Client-to-server jitter, 0–1000 ms")]
    #[serde(skip_serializing_if = "Option::is_none")]
    out_jitter: Option<f64>,
    #[arg(
        long,
        help = "Server-to-client packet loss, 0–0.5 percent (0.5 means 0.5%)"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    in_loss: Option<f64>,
    #[arg(long, help = "Client-to-server packet loss, 0–0.5 percent")]
    #[serde(skip_serializing_if = "Option::is_none")]
    out_loss: Option<f64>,
    #[arg(
        long,
        help = "What the line to the client carries, in megabits a second; 0 for as much as there is"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    in_rate: Option<f64>,
    #[arg(
        long,
        help = "What the line from the client carries, in megabits a second"
    )]
    #[serde(skip_serializing_if = "Option::is_none")]
    out_rate: Option<f64>,
    /// How many times slower the client works, which `rbx pf` sets.
    #[arg(skip)]
    #[serde(skip_serializing_if = "Option::is_none")]
    slower: Option<f64>,
}

impl NetworkValues {
    /// The part that Studio simulates itself.
    pub(super) fn lag(self) -> Self {
        Self {
            in_rate: None,
            out_rate: None,
            slower: None,
            ..self
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct NetworkRequest {
    action: String,
    player: Option<String>,
    preset: Option<Preset>,
    #[serde(default)]
    values: NetworkValues,
}

impl NetworkRequest {
    fn validate(&self) -> Result<()> {
        if !matches!(
            self.action.as_str(),
            "show" | "watch" | "set" | "reset" | "restore"
        ) {
            bail!("Network action must be show, watch, set, reset or restore");
        }
        if self.action == "watch" && self.player.is_none() {
            bail!("net watch tells what one player got: add -p 1");
        }
        if self.preset.is_some() && self.action != "set" {
            bail!("Only net set accepts --preset");
        }
        let mut count = 0;
        for (name, value, max) in [
            ("in-delay", self.values.in_delay, 1000.0),
            ("out-delay", self.values.out_delay, 1000.0),
            ("in-jitter", self.values.in_jitter, 1000.0),
            ("out-jitter", self.values.out_jitter, 1000.0),
            ("in-loss", self.values.in_loss, 0.5),
            ("out-loss", self.values.out_loss, 0.5),
            ("in-rate", self.values.in_rate, MOST_RATE),
            ("out-rate", self.values.out_rate, MOST_RATE),
        ] {
            if let Some(value) = value {
                if !value.is_finite() || !(0.0..=max).contains(&value) {
                    bail!("{name} must be a finite number between 0 and {max}");
                }
                count += 1;
            }
        }
        for (name, rate) in [
            ("in-rate", self.values.in_rate),
            ("out-rate", self.values.out_rate),
        ] {
            if rate.is_some_and(|rate| rate > 0.0 && rate < LEAST_RATE) {
                bail!("{name} is in megabits a second, at least {LEAST_RATE}; 0 lifts the limit");
            }
        }
        if let Some(slower) = self.values.slower {
            check_slower(slower)?;
            count += 1;
        }
        if (self.action == "set") != (count > 0 || self.preset.is_some()) {
            bail!("Only net set accepts values; set needs at least one value");
        }
        if self
            .player
            .as_ref()
            .is_some_and(|p| p.trim().is_empty() || p == "0")
        {
            bail!("Choose a play client name or a positive index");
        }
        if self.action == "restore" && self.player.is_none() {
            bail!("Restore requires --player; it restores that client's pre-override settings");
        }
        Ok(())
    }

    fn resolve_preset(&mut self) {
        if let Some(preset) = self.preset {
            let base = preset.values();
            self.values.in_delay = self.values.in_delay.or(base.in_delay);
            self.values.out_delay = self.values.out_delay.or(base.out_delay);
            self.values.in_jitter = self.values.in_jitter.or(base.in_jitter);
            self.values.out_jitter = self.values.out_jitter.or(base.out_jitter);
            self.values.in_loss = self.values.in_loss.or(base.in_loss);
            self.values.out_loss = self.values.out_loss.or(base.out_loss);
            self.values.in_rate = self.values.in_rate.or(base.in_rate);
            self.values.out_rate = self.values.out_rate.or(base.out_rate);
        }
    }
}

pub(crate) fn command(args: NetworkArgs) -> Result<()> {
    let request = NetworkRequest {
        action: args.action,
        player: args.player,
        preset: args.preset,
        values: args.values,
    };
    if request.action == "presets" {
        if request.preset.is_some()
            || request.player.is_some()
            || serde_json::to_value(&request.values)?
                .as_object()
                .is_some_and(|v| !v.is_empty())
        {
            bail!("net presets lists templates offline and accepts no settings or player");
        }
        let presets = Preset::NAMED.map(|preset| json!({"name":preset,"settings":preset.values()}));
        return print_json_output(
            &json!({"presets":presets,"units":{"delay":"ms per direction","jitter":"ms per direction","loss":"percent","rate":"megabits a second"}}),
            false,
        );
    }
    request.validate()?;
    let show = request.action == "show";
    let result = daemon_result(
        op::NETWORK_SIMULATION,
        None,
        serde_json::to_value(request)?,
        false,
        Some(&args.bridge),
    )?;
    if result["rows"].is_array() {
        return print_json_output(&received(&result), false);
    }
    if show {
        return print_json_output(&show_summary(&result), false);
    }
    print_json_output(&result, false)
}

/// A second of a player: the KB it got, whether the line counted them, and once
/// its game runs, ping, instances, frames and the longest of these in ms.
type Second = (f64, bool, Option<[f64; 4]>);

/// The seconds since the first packet of the line, or since the game began
/// where that came first or no line counts.
fn seconds(result: &Value) -> BTreeMap<i64, Second> {
    let line = result["lineSeconds"].as_array();
    let begins = |key: &str| -result[key].as_f64().unwrap_or(0.0);
    let (line_begins, game_begins) = (begins("lineAge"), begins("age"));
    let zero = line.map_or(game_begins, |_| line_begins.min(game_begins));
    let mut seconds = BTreeMap::<i64, Second>::new();
    let rows = result["rows"].as_array().into_iter().flatten();
    for row in rows.filter_map(|row| serde_json::from_value::<[f64; 6]>(row.clone()).ok()) {
        let [at, received, rest @ ..] = row;
        let second = (at + game_begins - zero).round() as i64;
        seconds.insert(second, (received, false, Some(rest)));
    }
    // The game tells of a second a moment later than the line does.
    let told = seconds.keys().next_back().copied();
    for (at, received) in line.into_iter().flatten().enumerate() {
        let second = at as i64 + (line_begins - zero).round() as i64;
        if told.is_some_and(|told| second > told) {
            break;
        }
        let second = seconds.entry(second).or_default();
        (second.0, second.1) = (received.as_f64().unwrap_or(0.0), true);
    }
    seconds
}

/// What a player got of its server, a line for each second in which something
/// happened and one for all alike ones between two of these.
fn received(result: &Value) -> Value {
    const QUIET_KB: f64 = 5.0;
    let mut spans = Vec::<Vec<(i64, Second)>>::new();
    let seconds = seconds(result);
    let runs = seconds.iter().find(|(_, second)| second.2.is_some());
    let runs = runs.map_or(i64::MAX, |(at, _)| *at);
    for (at, second) in seconds {
        let last = spans.last().and_then(|span| span.last());
        let goes_on = last.is_some_and(|(_, last)| match (last.2, second.2) {
            (Some(before), Some(now)) => {
                last.0 < QUIET_KB
                    && second.0 < QUIET_KB
                    && (before[1] - now[1]).abs() < 0.01 * before[1]
            }
            (before, now) => before.is_none() && now.is_none(),
        });
        match spans.last_mut() {
            Some(span) if goes_on => span.push((at, second)),
            _ => spans.push(vec![(at, second)]),
        }
    }
    let line = |span: &Vec<(i64, Second)>| {
        let (first, last) = (span[0].0, span[span.len() - 1].0);
        let count = span.len() as f64;
        let received = span.iter().map(|(_, second)| second.0).sum::<f64>() / count;
        let time = if first == last {
            format!("{first} s")
        } else {
            format!("{first}-{last} s")
        };
        // Studio's own figure is rough, and far too high in a burst.
        let about = if span[0].1.1 { "" } else { "about " };
        let rows = span.iter().filter_map(|(_, second)| second.2);
        let rows = rows.collect::<Vec<_>>();
        let Some([_, instances, ..]) = rows.last() else {
            let what = if last < runs {
                "the game does not run there yet"
            } else {
                "no frame came"
            };
            return format!("{time}: {received:.0} KB/s, {what}");
        };
        let most = |at: usize| rows.iter().map(|row| row[at]).fold(0.0, f64::max);
        let frames = rows.iter().map(|row| row[2]).sum::<f64>() / count;
        format!(
            "{time}: {about}{received:.0} KB/s, ping {:.0} ms, {instances} instances, {frames:.0} frames/s, longest {:.0} ms",
            most(0),
            most(3)
        )
    };
    let mut told = json!({"received": spans.iter().map(line).collect::<Vec<_>>()});
    if !result["line"].is_null() {
        told["line"] = result["line"].clone();
    }
    told
}

const LEAST_RATE: f64 = 0.05;
const MOST_RATE: f64 = 1000.0;
const MOST_SLOWER: f64 = 50.0;

/// Has one client work so many times slower, or tells how many times it does.
pub(crate) fn processor(
    player: &str,
    slower: Option<f64>,
    bridge: &BridgeConnectionArgs,
) -> Result<()> {
    let request = NetworkRequest {
        action: if slower.is_some() { "set" } else { "show" }.into(),
        player: Some(player.to_string()),
        preset: None,
        values: NetworkValues {
            slower,
            ..Default::default()
        },
    };
    request.validate()?;
    let result = daemon_result(
        op::NETWORK_SIMULATION,
        None,
        serde_json::to_value(request)?,
        false,
        Some(bridge),
    )?;
    let slower = result["settings"]["slower"].as_f64().unwrap_or(1.0);
    print_json_output(&json!({"player": player, "timesSlower": slower}), false)
}

/// A window saves its settings one to two seconds after one of them changed.
const WINDOW_HAS_SAVED: Duration = Duration::from_secs(4);

// NetworkSettings belong to a process. Never pretend a shared process is a
// per-client override, or change the server's settings in place of a client.
fn verify_scope(
    clients: &[Value],
    runtime: &str,
    pid: u32,
    client: bool,
    mutation: bool,
) -> Result<()> {
    for entry in clients {
        if !client
            && mutation
            && entry["role"]
                .as_str()
                .is_some_and(|role| role.starts_with("play-"))
            && entry["launchEditRuntimeId"].as_str() == Some(runtime)
        {
            bail!("Use --player to change network simulation during Play");
        }
        if entry["pid"].as_u64() != Some(u64::from(pid))
            || entry["runtimeId"].as_str() == Some(runtime)
        {
            continue;
        }
        let role = entry["role"].as_str().unwrap_or_default();
        if client && role == BRIDGE_ROLE_PLAY_CLIENT {
            bail!(
                "This Studio process hosts multiple play clients; independent network simulation is unavailable in this layout"
            );
        }
        if client && role == "edit" {
            let selected = clients
                .iter()
                .find(|entry| entry["runtimeId"].as_str() == Some(runtime));
            if selected.is_some_and(|selected| {
                selected["placeId"] != entry["placeId"] || selected["gameId"] != entry["gameId"]
            }) {
                bail!(
                    "This Studio process also hosts another place; its network settings cannot be changed independently"
                );
            }
        }
        if !client && mutation && role.starts_with("play-") {
            bail!("Use --player to change network simulation during Play");
        }
    }
    Ok(())
}

/// Gives the clients of a new session their connections and says which: that of
/// `connections`, which their players had before a restart, or else `every`.
pub(super) fn connect(
    bridge: &BridgeServer,
    connections: &BTreeMap<String, Value>,
    every: Every,
    clients: &[Value],
) -> Map<String, Value> {
    let connected = clients.iter().filter_map(|client| {
        let player = client["playerName"].as_str()?;
        let settings = connections.get(player).cloned();
        let settings = settings.or_else(|| every.settings())?;
        let parameters = json!({"action": "set", "player": player, "values": settings});
        let told = match result(&parameters, bridge, 5.0) {
            Ok(answer) => told(&answer),
            Err(error) => json!(format!("error: {error:#}")),
        };
        Some((player.to_string(), told))
    });
    connected.collect()
}

/// A connection in short: the preset it is, or its six values.
fn told(answer: &Value) -> Value {
    let summary = show_summary(answer);
    let net = match (&summary["preset"], summary["active"] == true) {
        (_, false) => json!(Preset::Off),
        (Value::Null, _) => summary["settings"].clone(),
        (preset, _) => preset.clone(),
    };
    match (net.as_str(), answer["settings"]["slower"].as_f64()) {
        (Some("off"), Some(times)) => json!(format!("{times} times slower")),
        (Some(net), Some(times)) => json!(format!("{net}, {times} times slower")),
        _ => net,
    }
}

/// The connection in the settings file, value by value as it is written there.
#[derive(Debug, PartialEq)]
struct Stored([String; 6]);

impl Stored {
    const NAMES: [(&str, &str); 6] = [
        ("inDelay", "InboundNetworkMinDelayMs"),
        ("outDelay", "OutboundNetworkMinDelayMs"),
        ("inJitter", "InboundNetworkJitterMs"),
        ("outJitter", "OutboundNetworkJitterMs"),
        ("inLoss", "InboundNetworkLossPercent"),
        ("outLoss", "OutboundNetworkLossPercent"),
    ];

    fn of(net: Preset) -> Self {
        let values = json!(net.values());
        Self(Self::NAMES.map(|(key, _)| values[key].to_string()))
    }

    fn at(settings: &str, name: &str) -> Option<Range<usize>> {
        let tag = format!("<float name=\"{name}\">");
        let start = settings.find(&tag)? + tag.len();
        Some(start..start + settings[start..].find('<')?)
    }

    fn read(settings: &str) -> Option<Self> {
        let mut values = [const { String::new() }; 6];
        for (value, (_, name)) in values.iter_mut().zip(Self::NAMES) {
            *value = settings[Self::at(settings, name)?].to_string();
        }
        Some(Self(values))
    }

    /// `settings` with this connection; None for a file Studio is writing.
    fn put_in(&self, settings: &str) -> Option<String> {
        let mut settings = settings.to_string();
        for (value, (_, name)) in self.0.iter().zip(Self::NAMES) {
            settings.replace_range(Self::at(&settings, name)?, value);
        }
        settings
            .trim_end()
            .ends_with("</roblox>")
            .then_some(settings)
    }

    fn save(&self) -> Option<()> {
        let file = studio_settings_file()?;
        let settings = std::fs::read_to_string(&file).ok()?;
        if let Err(error) = write_utf8_file(&file, &self.put_in(&settings)?) {
            log_global(
                5,
                format_args!("[renium] Studio's settings keep the network of a test: {error:#}"),
            );
        }
        Some(())
    }
}

/// The user's own connection in the settings every Studio starts with. The
/// windows of a test read theirs there, and each window writes what it
/// simulates into them. Whoever causes that holds this one, and the last to
/// let go puts it back, however the test ends.
pub(super) struct Own(Stored);

impl Own {
    fn hold() -> Option<Arc<Self>> {
        static HELD: Mutex<Weak<Own>> = Mutex::new(Weak::new());
        let mut held = HELD.lock_recover();
        held.upgrade().or_else(|| {
            let settings = std::fs::read_to_string(studio_settings_file()?).ok()?;
            let own = Arc::new(Self(Stored::read(&settings)?));
            *held = Arc::downgrade(&own);
            Some(own)
        })
    }
}

impl Drop for Own {
    fn drop(&mut self) {
        self.0.save();
    }
}

/// Windows that open while the answer is held start with the connection `net`.
pub(super) fn lend(net: Preset) -> Option<Arc<Own>> {
    let own = Own::hold()?;
    Stored::of(net).save();
    Some(own)
}

pub(crate) fn result(
    parameters: &Value,
    bridge: &BridgeServer,
    wait_seconds: f64,
) -> Result<Value> {
    let mut parameters = parameters.clone();
    let object = parameters
        .as_object_mut()
        .context("Expected network options")?;
    object.remove("bridgeWaitSeconds");
    object.remove("bridgePorts");
    let mut request: NetworkRequest = serde_json::from_value(parameters)?;
    request.validate()?;
    let own_limits = [
        request.values.in_rate,
        request.values.out_rate,
        request.values.slower,
    ];
    let anew = own_limits.iter().any(Option::is_some)
        || matches!(request.action.as_str(), "reset" | "restore");
    request.resolve_preset();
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
    let pid = bridge.studio_pid_for_runtime(target, &pin.runtime_id)?;
    let mut clients = bridge.list_bridge_clients();
    for entry in &mut clients {
        let runtime = entry["runtimeId"]
            .as_str()
            .context("Network inventory omitted runtime identity")?;
        let target = match entry["role"].as_str() {
            Some("edit") => BridgeTarget::Edit,
            Some("play-client") => BridgeTarget::Client,
            Some("play-server") => BridgeTarget::Main,
            _ => continue,
        };
        entry["pid"] = json!(bridge.studio_pid_for_runtime(target, runtime)?);
    }
    verify_scope(
        &clients,
        &pin.runtime_id,
        pid,
        client,
        !matches!(request.action.as_str(), "show" | "watch"),
    )?;
    let was = weak::of(pid);
    let NetworkValues {
        in_rate,
        out_rate,
        slower,
        ..
    } = request.values;
    let limits = match request.action.as_str() {
        "show" | "watch" => was,
        "set" => weak::Weak {
            in_rate: in_rate.unwrap_or(was.in_rate),
            out_rate: out_rate.unwrap_or(was.out_rate),
            slower: slower.unwrap_or(was.slower),
        },
        _ => weak::Weak::NOT,
    };
    let shares = |entry: &Value| {
        entry["pid"].as_u64() == Some(u64::from(pid)) && entry["role"] == BRIDGE_ROLE_EDIT
    };
    let asked = limits != was || limits.is_limited();
    let anew = anew && client && weak::was_there_before(pid) && !clients.iter().any(shares);
    if limits != was || anew {
        if !client {
            bail!(
                "Only a running test can have lines of limited speed: `rbx play -s -p 1 --net slow`, or `rbx net set -p 1` in one started with `-p 1 --mode play`"
            );
        }
        let entry = |runtime: &str| {
            clients
                .iter()
                .find(|entry| entry["runtimeId"].as_str() == Some(runtime))
        };
        let launch = entry(&pin.runtime_id).map(|entry| &entry["launchEditRuntimeId"]);
        let server = clients
            .iter()
            .find(|entry| {
                entry["role"] == BRIDGE_ROLE_PLAY_SERVER
                    && Some(&entry["launchEditRuntimeId"]) == launch
            })
            .and_then(|entry| entry["pid"].as_u64())
            .context("The server of this player is not connected");
        let done = server.and_then(|server| weak::set(pid, server as u32, limits, anew));
        // A player that nobody limited needs nothing of this.
        if asked {
            done?;
        }
    }
    let changes = json!(request.values.lag());
    let action = match request.action.as_str() {
        "set" if changes == json!({}) => "show",
        action => action,
    };
    let reads = matches!(action, "show" | "watch");
    let own = (client && !reads).then(Own::hold).flatten();
    let mut parameters = json!({"action": action, "values": changes, "client": client});
    if client && !matches!(request.action.as_str(), "show" | "watch") {
        parameters["realTime"] = json!(limits.is_limited());
    }
    let mut result = bridge
        .call_for_selector_runtime_with_timeout(
            "networkSimulation",
            parameters,
            target,
            request.player.as_deref(),
            Some(&pin.runtime_id),
            Some(Duration::from_secs(3)),
        )
        .context("Network simulation failed")?;
    if own.is_some() {
        std::thread::spawn(move || {
            std::thread::sleep(WINDOW_HAS_SAVED);
            drop(own);
        });
    }
    ensure_plugin_api_ok(&result)?;
    if request.action == "watch" {
        result["line"] = json!(weak::line(pid));
        if let Some((seconds, age)) = weak::seconds(pid) {
            result["lineSeconds"] = json!(seconds);
            result["lineAge"] = json!(age);
        }
        return Ok(result);
    }
    result["pid"] = json!(pid);
    result["player"] = json!(request.player);
    result["preset"] = json!(request.preset);
    limits.write(&mut result["settings"]);
    if let Some(line) = limits.has_line().then(|| weak::line(pid)).flatten() {
        result["line"] = line;
    }
    if request.action == "show" {
        return Ok(result);
    }
    if !client && show_summary(&result)["active"] == true {
        result["note"] = json!(
            "every client of every test has this connection from its join on, also in windows opened later, until `rbx net reset`; -p N changes one client of a running test"
        );
    }
    if let Ok(edit) = bridge.runtime_pin_for_selector(BridgeTarget::Edit, None)
        && let Some(player) = clients
            .iter()
            .find(|entry| entry["runtimeId"].as_str() == Some(&pin.runtime_id))
            .and_then(|entry| entry["playerName"].as_str())
    {
        let kept = (request.action == "set").then(|| result["settings"].clone());
        sessions::connects(&edit.runtime_id, player.to_string(), kept);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_player_of_a_start_is_told_with_its_connection() {
        let set = |net, slower| Every { net, slower }.settings();
        assert_eq!(set(None, None), None);
        assert_eq!(set(None, Some(4.0)), Some(json!({"slower": 4.0})));
        let both = set(Some(Preset::High), Some(4.0)).unwrap();
        assert_eq!(both["slower"], 4.0);
        assert_eq!(both["inDelay"], 100.0);
        let answer = |net: Preset, slower: f64| {
            let mut settings = json!(net.values());
            settings["slower"] = json!(slower);
            told(&json!({"settings": settings}))
        };
        assert_eq!(answer(Preset::Off, 4.0), "4 times slower");
        assert_eq!(answer(Preset::High, 4.0), "high, 4 times slower");
        assert_eq!(slower_argument("off").unwrap(), 1.0);
        assert!(slower_argument("99x").is_err() && slower_argument("nokia").is_err());
    }

    #[test]
    fn network_validation_rejects_partial_invalid_requests_before_mutation() {
        for value in [f64::NAN, f64::INFINITY, -1.0, 1000.01] {
            let request = NetworkRequest {
                action: "set".into(),
                player: Some("1".into()),
                preset: None,
                values: NetworkValues {
                    in_delay: Some(value),
                    ..Default::default()
                },
            };
            assert!(request.validate().is_err());
        }
        for (action, values, ok) in [
            ("set", json!({}), false),
            ("show", json!({"inDelay":1}), false),
            ("set", json!({"outLoss":0.51}), false),
            (
                "set",
                json!({"outLoss":0.5,"inDelay":1000,"outDelay":250,"inJitter":500,"outJitter":1000}),
                true,
            ),
            ("set", json!({"outDelay":1000.01}), false),
            ("set", json!({"inJitter":1000.01}), false),
            ("set", json!({"outJitter":1000.01}), false),
            ("set", json!({"inRate":0.01}), false),
            ("set", json!({"inRate":0}), true),
            ("set", json!({"slower":0.5}), false),
            ("set", json!({"slower":4}), true),
            ("reset", json!({}), true),
        ] {
            let request: NetworkRequest =
                serde_json::from_value(json!({"action":action,"player":"1","values":values}))
                    .unwrap();
            assert_eq!(request.validate().is_ok(), ok);
        }
        assert!(
            serde_json::from_value::<NetworkRequest>(json!({"action":"set","values":{"other":1}}))
                .is_err()
        );
    }

    #[test]
    fn quiet_seconds_are_told_together() {
        let row = |second: i32, received: f64, instances: i32| {
            json!([second, received, 40 + second, instances, 60, 17])
        };
        let rows = [
            row(0, 90.4, 500),
            row(1, 80.0, 900),
            row(2, 1.0, 1000),
            row(3, 0.0, 1001),
            row(4, 2.0, 1000),
            row(5, 1.0, 2000),
        ];
        assert_eq!(
            received(&json!({"rows": rows, "age": 6.3, "line": null})),
            json!({"received": [
                "0 s: about 90 KB/s, ping 40 ms, 500 instances, 60 frames/s, longest 17 ms",
                "1 s: about 80 KB/s, ping 41 ms, 900 instances, 60 frames/s, longest 17 ms",
                "2-4 s: about 1 KB/s, ping 44 ms, 1000 instances, 60 frames/s, longest 17 ms",
                "5 s: about 1 KB/s, ping 45 ms, 2000 instances, 60 frames/s, longest 17 ms",
            ]})
        );
        // The line counts from the join on, and more exactly.
        let joined = json!({
            "rows": [row(0, 90.4, 500), row(1, 80.0, 900), row(3, 1.0, 900)],
            "age": 4.4, "lineAge": 7.5, "lineSeconds": [120, 122, 121, 99, 3, 2, 1, 1]
        });
        assert_eq!(
            received(&joined),
            json!({"received": [
                "0-2 s: 121 KB/s, the game does not run there yet",
                "3 s: 99 KB/s, ping 40 ms, 500 instances, 60 frames/s, longest 17 ms",
                "4 s: 3 KB/s, ping 41 ms, 900 instances, 60 frames/s, longest 17 ms",
                "5 s: 2 KB/s, no frame came",
                "6 s: 1 KB/s, ping 43 ms, 900 instances, 60 frames/s, longest 17 ms",
            ]})
        );
        // It was limited while the game ran already.
        let later = json!({"rows": rows[..3], "age": 3.0, "lineAge": 1.1, "lineSeconds": [7]});
        assert_eq!(
            received(&later)["received"][2],
            "2 s: 7 KB/s, ping 42 ms, 1000 instances, 60 frames/s, longest 17 ms"
        );
    }

    #[test]
    fn a_connection_is_told_by_its_preset() {
        for preset in Preset::NAMED {
            let mut settings = json!(preset.values());
            // Studio's plugin knows these six alone.
            assert_eq!(json!(preset.values().lag()).as_object().unwrap().len(), 6);
            assert_eq!(
                show_summary(&json!({"settings": settings}))["preset"],
                json!(preset)
            );
            settings["slower"] = json!(4);
            assert_eq!(
                show_summary(&json!({"settings": settings}))["preset"],
                json!(preset)
            );
            settings["inRate"] = json!(3);
            assert!(show_summary(&json!({"settings": settings}))["preset"].is_null());
        }
        let mut idle = json!(Preset::Off.values());
        idle["slower"] = json!(4);
        assert_eq!(show_summary(&json!({"settings": idle}))["active"], false);
    }

    #[test]
    fn the_connection_of_a_test_leaves_the_settings_as_they_were() {
        let line = |name: &str, value: &str| format!("\t<float name=\"{name}\">{value}</float>\n");
        let lines = Stored::NAMES.map(|(_, name)| line(name, "0")).concat();
        let settings = format!("<roblox>\n{}{lines}</roblox>\n", line("Rate", "7"));
        let own = Stored::read(&settings).unwrap();
        let lent = Stored::of(Preset::High).put_in(&settings).unwrap();
        for (_, name) in Stored::NAMES {
            let high = match name {
                name if name.ends_with("MinDelayMs") => "100.0",
                name if name.ends_with("JitterMs") => "15.0",
                _ => "0.1",
            };
            assert!(lent.contains(&line(name, high)), "{name}: {lent}");
        }
        assert_eq!(own.put_in(&lent).unwrap(), settings);
        assert_eq!(own.put_in(&lent[..lent.len() - 4]), None);
        assert_eq!(Stored::read("<roblox></roblox>"), None);
    }

    #[test]
    fn windows_of_a_test_start_with_its_connection_and_the_own_one_comes_back() {
        if !crate::tests::support::runs_for_a_new_user(
            "studio::automation::network::tests::windows_of_a_test_start_with_its_connection_and_the_own_one_comes_back",
        ) {
            return;
        }
        #[cfg(target_os = "linux")]
        {
            let user = "prefix/drive_c/users/me/AppData/Local/Roblox";
            let folder = crate::studio::renium::data().unwrap().join(user);
            std::fs::create_dir_all(folder).unwrap();
        }
        let file = studio_settings_file().unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        assert!(
            lend(Preset::High).is_none(),
            "a Studio that never ran has no settings"
        );
        let lines = Stored::NAMES.map(|(_, name)| format!("<float name=\"{name}\">0</float>\n"));
        let own = format!("<roblox>\n{}</roblox>\n", lines.concat());
        std::fs::write(&file, &own).unwrap();
        let held = || std::fs::read_to_string(&file).unwrap();
        let (first, second) = (lend(Preset::High).unwrap(), lend(Preset::Mid).unwrap());
        assert_eq!(Stored::read(&held()), Some(Stored::of(Preset::Mid)));
        drop(first);
        assert_ne!(held(), own, "another window still starts with it");
        drop(second);
        assert_eq!(held(), own);
    }

    #[test]
    fn a_connection_of_every_window_is_set_and_told_by_edit() {
        use crate::studio::automation::play_state_tests::answering;
        use crate::studio::bridge::routing_tests::{edit_info, fixture};
        let bridge = fixture();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let _edit = answering(
            std::process::id(),
            &bridge,
            edit_info("edit", 20),
            move |method, params| {
                assert_eq!(method, "networkSimulation");
                seen.lock().unwrap().push(params.clone());
                let settings = match params["action"] == "reset" {
                    true => Preset::Off.values(),
                    false => Preset::High.values(),
                };
                json!({ "ok": true, "settings": settings.lag() })
            },
        );
        let net = |parameters: Value| result(&parameters, &bridge, 1.0);
        let set = net(json!({ "action": "set", "preset": "high" })).unwrap();
        assert_eq!(
            (&set["preset"], &set["player"]),
            (&json!("high"), &Value::Null)
        );
        assert!(
            set["note"]
                .as_str()
                .unwrap()
                .contains("until `rbx net reset`")
        );
        let sent = asked.lock().unwrap().pop().unwrap();
        assert_eq!(sent["values"], json!(Preset::High.values().lag()));
        assert_eq!(
            (&sent["action"], &sent["client"]),
            (&json!("set"), &json!(false))
        );
        assert!(net(json!({ "action": "reset" })).unwrap()["note"].is_null());
        assert!(net(json!({ "action": "show" })).unwrap()["note"].is_null());
        let limited = net(json!({ "action": "set", "values": { "inRate": 2.0 } })).unwrap_err();
        assert!(
            limited.to_string().starts_with("Only a running test"),
            "{limited}"
        );
    }

    #[test]
    fn a_value_beside_a_preset_replaces_only_its_own() {
        let mut request: NetworkRequest = serde_json::from_value(
            json!({ "action": "set", "preset": "high", "values": { "inDelay": 7.0, "outRate": 2.0 } }),
        )
        .unwrap();
        request.resolve_preset();
        let mut wanted = json!(Preset::High.values());
        let plain = json!({ "settings": wanted });
        wanted["inDelay"] = json!(7.0);
        wanted["outRate"] = json!(2.0);
        let given = json!(request.values);
        assert_eq!(given, wanted);
        assert_eq!(told(&plain), "high");
        assert_eq!(told(&json!({ "settings": given })), given);
        assert_eq!(told(&json!({ "settings": Preset::Off.values() })), "off");
    }

    #[test]
    fn network_scope_never_broadcasts_or_retargets_another_client() {
        let clients = vec![
            json!({"pid":1,"role":"edit","runtimeId":"edit"}),
            json!({"pid":1,"role":"play-client","runtimeId":"one"}),
            json!({"pid":2,"role":"play-client","runtimeId":"two"}),
        ];
        assert!(verify_scope(&clients, "one", 1, true, true).is_ok());
        assert!(verify_scope(&clients, "edit", 1, false, true).is_err());
        assert!(verify_scope(&clients, "edit", 1, false, false).is_ok());
        let mut shared = clients;
        shared.push(json!({"pid":1,"role":"play-client","runtimeId":"three"}));
        assert!(verify_scope(&shared, "one", 1, true, true).is_err());
    }
}
