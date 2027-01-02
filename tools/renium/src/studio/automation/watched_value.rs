//! A value on the server beside a run on a client: `rbx lc --server`.
use super::*;

/// How long a value that stays as it was is given to change, and one that
/// keeps changing to come to rest.
const UNCHANGED: usize = 10;
const CHANGING: usize = 50;
/// The test itself waits, so that this takes no longer than its frames.
const READ_PAUSE: &str = "task.wait(0.1) ";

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
        watched.before = watched.read("")?;
        Ok(watched)
    }

    fn read(&self, pause: &str) -> Result<Value> {
        let mut parameters = self.parameters.clone();
        let code = self.parameters["code"].as_str().unwrap_or_default();
        parameters["code"] = json!(format!("{pause}{code}"));
        daemon_result(op::LUAU, None, parameters, false, Some(self.bridge))
            .map(|run| result_text::compact_value(&returned_value(&run)))
            .context("--server")
    }

    pub(super) fn after(self) -> Result<Value> {
        let after = at_rest(&self.before, |pause| self.read(pause))?;
        Ok(json!({"before": self.before, "after": after}))
    }
}

/// The value `read` gives once it has changed and come to rest.
fn at_rest(before: &Value, mut read: impl FnMut(&str) -> Result<Value>) -> Result<Value> {
    let mut last = read("")?;
    for reads in 1.. {
        let now = read(READ_PAUSE)?;
        let limit = match (now == last, now == *before) {
            (true, false) => 0,
            (true, true) => UNCHANGED,
            _ => CHANGING,
        };
        last = now;
        if reads >= limit {
            break;
        }
    }
    Ok(last)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_is_read_until_it_changed_and_rests() {
        let after = |values: fn(usize) -> usize| {
            let mut reads = 0;
            let value = at_rest(&json!(5), |_| {
                reads += 1;
                Ok(json!(values(reads)))
            });
            (value.unwrap(), reads)
        };
        assert_eq!(after(|_| 4), (json!(4), 2));
        assert_eq!(
            after(|read| 9 - read.min(5)),
            (json!(4), 6),
            "it counts down"
        );
        assert_eq!(after(|_| 5), (json!(5), UNCHANGED + 1), "it stays");
        assert_eq!(after(|read| if read < 5 { 5 } else { 3 }), (json!(3), 6));
        assert_eq!(after(|read| read + 9).1, CHANGING + 1, "it never rests");
        assert!(at_rest(&json!(5), |_| bail!("the test ended")).is_err());
    }
}
