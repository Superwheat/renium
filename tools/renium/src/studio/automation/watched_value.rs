//! A value on the server beside a run on a client: `rbx lc --server`.
use super::*;

/// How long a value that stays as it was is given to change, and one that
/// keeps changing to come to rest.
const UNCHANGED: Duration = Duration::from_secs(1);
const CHANGING: Duration = Duration::from_secs(5);
const READ_PAUSE: Duration = Duration::from_millis(100);

pub(super) struct Watched<'a> {
    parameters: Value,
    bridge: &'a BridgeConnectionArgs,
    before: Value,
}

impl<'a> Watched<'a> {
    pub(super) fn before(value: &str, args: &'a ExecuteLuauArgs) -> Result<Self> {
        let mut watched = Self {
            parameters: json!({
                "code": returning_body(value, "--server value")?,
                "server": true,
                "player": args.player,
                "bridgeWaitSeconds": args.bridge.wait_seconds,
                "bridgePorts": args.bridge.ports,
            }),
            bridge: &args.bridge,
            before: Value::Null,
        };
        watched.before = watched.read()?;
        Ok(watched)
    }

    fn read(&self) -> Result<Value> {
        let parameters = self.parameters.clone();
        daemon_result(op::LUAU, None, parameters, false, Some(self.bridge))
            .map(|run| result_text::compact_value(&returned_value(&run)))
            .context("--server")
    }

    pub(super) fn after(self) -> Result<Value> {
        let started = Instant::now();
        let mut last = self.read()?;
        loop {
            thread::sleep(READ_PAUSE);
            let now = self.read()?;
            let limit = match (now == last, now == self.before) {
                (true, false) => Duration::ZERO,
                (true, true) => UNCHANGED,
                _ => CHANGING,
            };
            last = now;
            if started.elapsed() >= limit {
                return Ok(json!({"before": self.before, "after": last}));
            }
        }
    }
}

/// `server: 500 -> 400`, and of a table the fields that changed.
pub(super) fn line(watched: &Value) -> String {
    let (before, after) = (&watched["before"], &watched["after"]);
    let mut changes = Vec::new();
    changed("", before, after, &mut changes);
    match changes.is_empty() {
        true => format!(
            "server: {} (unchanged)",
            result_text::value_text(after, false)
        ),
        false => format!("server: {}", changes.join(", ")),
    }
}

fn changed(name: &str, before: &Value, after: &Value, changes: &mut Vec<String>) {
    let inner = |key: &str| match name {
        "" => key.to_string(),
        _ => format!("{name}.{key}"),
    };
    match (before, after) {
        _ if before == after => {}
        (Value::Object(old), Value::Object(new)) => {
            for key in old
                .keys()
                .chain(new.keys().filter(|key| !old.contains_key(*key)))
            {
                changed(&inner(key), &before[key], &after[key], changes);
            }
        }
        (Value::Array(old), Value::Array(new)) => {
            for at in 0..old.len().max(new.len()) {
                changed(
                    &inner(&(at + 1).to_string()),
                    &before[at],
                    &after[at],
                    changes,
                );
            }
        }
        _ => {
            let [before, after] =
                [before, after].map(|value| result_text::value_text(value, false));
            let space = if name.is_empty() { "" } else { " " };
            changes.push(format!("{name}{space}{before} -> {after}"));
        }
    }
}
