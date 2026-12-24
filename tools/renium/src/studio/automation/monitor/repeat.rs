//! `rbx perf --repeat`: what of the game grew with the runs of a chunk.
use super::super::heap::{self, Amounts, Holdings};
use super::*;

pub(super) const INSTANCES: &str = include_str!("instances.luau");
const RUNS: std::ops::RangeInclusive<u64> = 2..=2000;
/// The most runs before the first look: they fill what the game keeps once.
const FIRST_RUNS: u64 = 5;
/// What of a run at least stays behind of a thing that grows with the runs.
const LEAST_A_RUN: f64 = 0.25;
const CONNECTION: &str = "RBXScriptConnection";
/// The objects and bytes that come without a leak, however few the runs: a
/// chunk rbx keeps leaves a dozen functions and tables, the game's own scripts
/// a few kilobytes. A connection comes from nothing but a leak.
const LEAST_OBJECTS: f64 = 15.0;
const LEAST_BYTES: f64 = 6.0 * 1024.0;
/// How long what the runs started may take to end by itself.
const SETTLE: Duration = Duration::from_secs(2);
const MEASURED_SECONDS: f64 = 1.0;
/// Milliseconds a frame that a script's time changes by without a reason.
const TIME_NOISE: f64 = 0.1;

/// What one side of a Play holds, and what its scripts take a frame.
struct Side {
    server: bool,
    heap: PathBuf,
    held: Holdings,
    /// How many there were at the look before and are now, of what grew.
    instances: [Amounts; 2],
    times: Amounts,
}

pub(super) fn command(args: &MonitorArgs, runs: &str, code: &str) -> Result<Value> {
    let runs = runs.parse().ok().filter(|runs| RUNS.contains(runs));
    let runs = runs.with_context(|| {
        format!(
            "--repeat takes how often, {} to {}, and what to run: `rbx perf -p 1 --repeat 300 'LUAU'`",
            RUNS.start(),
            RUNS.end()
        )
    })?;
    if args.player.is_none() && !args.server {
        bail!(
            "--repeat runs in a Play: `rbx perf -p 1 --repeat {runs} 'LUAU'` on a client, --server in place of -p 1 on the server"
        );
    }
    validate_luau_syntax(code)?;
    let first = FIRST_RUNS.min(runs / 2);
    let measured = runs - first;
    repeat(args, first, code)?;
    let before = sides(args, None)?;
    let started = Instant::now();
    repeat(args, measured, code)?;
    let seconds = (started.elapsed().as_secs_f64() * 10.0).round() / 10.0;
    let after = sides(args, Some(measured))?;
    let mut result = json!({"runs": runs, "measured": measured, "seconds": seconds});
    for (before, after) in before.iter().zip(&after) {
        let side = if after.server { "server" } else { "client" };
        result[side] = match grown(before, after, measured, args.top.unwrap_or(5)) {
            grown if grown.is_empty() => json!("nothing grew with the runs"),
            mut grown => {
                grown.insert("heap".into(), json!(after.heap));
                Value::Object(grown)
            }
        };
    }
    Ok(result)
}

fn repeated(runs: u64, code: &str) -> String {
    format!(
        "(function(run) for _ = 1, {runs} do run() task.wait() end end)(function() {code}\nend)"
    )
}

/// The connections and threads of the runs stay for the look after them.
fn repeat(args: &MonitorArgs, runs: u64, code: &str) -> Result<()> {
    let timeout = (runs as f64 + 30.0).min(MAX_RUN_SECONDS);
    let parameters = json!({"code": repeated(runs, code), "timeout": timeout, "keepAlive": true});
    run_with(args, args.server, parameters).map(drop)
}

/// Looks at every side, `after` that many runs or before them.
fn sides(args: &MonitorArgs, after: Option<u64>) -> Result<Vec<Side>> {
    thread::sleep(SETTLE);
    let client = args.player.is_some().then(|| side(args, false, after));
    client
        .into_iter()
        .chain([side(args, true, after)])
        .collect()
}

fn side(args: &MonitorArgs, server: bool, after: Option<u64>) -> Result<Side> {
    let mut parameters = Parameters {
        action: "start".into(),
        capture_id: None,
        seconds: Some(MEASURED_SECONDS),
        top: args.top,
        player: args.player.clone().filter(|_| !server),
        server,
        target: None,
        output_path: None,
    };
    let started = ask(args, &parameters)?;
    thread::sleep(Duration::from_secs_f64(MEASURED_SECONDS));
    parameters.action = "stop".into();
    parameters.seconds = None;
    parameters.capture_id = started["captureId"].as_str().map(str::to_owned);
    let measured = ask(args, &parameters)?;
    let times = measured["scripts"].as_array().into_iter().flatten();
    let count = || -> Result<[Amounts; 2]> {
        let least = after.unwrap_or(0) as f64 * LEAST_A_RUN;
        let code = format!(
            "local AFTER, LEAST = {}, {least} {INSTANCES}",
            after.is_some()
        );
        let mut counts = returned_value(&run(args, server, &code, 30.0)?);
        Ok(["was", "now"]
            .map(|look| serde_json::from_value(counts[look].take()).unwrap_or_default()))
    };
    // The game keeps the counts between the looks, and both heaps hold them.
    let first = after.is_none().then(count).transpose()?;
    let heap = captures::new_file("heap.json")?;
    ask(
        args,
        &Parameters {
            action: "heap".into(),
            capture_id: None,
            target: Some(if server { "server" } else { "client" }.into()),
            output_path: Some(heap.clone()),
            ..parameters
        },
    )?;
    let instances = first.map_or_else(count, Ok)?;
    Ok(Side {
        server,
        held: heap::holdings(&heap)?,
        heap,
        instances,
        times: times
            .filter_map(|script| Some((script["script"].as_str()?.into(), script["ms"].as_f64()?)))
            .collect(),
    })
}

/// What grew with the runs, script memory by the smallest table that one can
/// leave behind.
fn grown(before: &Side, after: &Side, runs: u64, top: usize) -> Map<String, Value> {
    let each = |amount: f64| amount / runs as f64;
    let least_count = LEAST_A_RUN * runs as f64;
    let more = |before: &Amounts, after: &Amounts, name: &str| {
        after.get(name).unwrap_or(&0.0) - before.get(name).unwrap_or(&0.0)
    };
    let lines = |before: &Amounts, after: &Amounts, least: f64, shown: &dyn Fn(f64) -> String| {
        let mut grown = after
            .iter()
            .map(|(name, now)| (name, more(before, after, name), now))
            .filter(|(name, more, _)| {
                *more
                    >= if *name == CONNECTION {
                        least_count
                    } else {
                        least
                    }
            })
            .collect::<Vec<_>>();
        grown.sort_by(|a, b| b.1.total_cmp(&a.1));
        grown
            .iter()
            .take(top)
            .map(|(name, more, now)| {
                format!("{name}: {} a run, {} now", shown(each(*more)), shown(**now))
            })
            .collect::<Vec<_>>()
    };
    let count = |amount: f64| ((amount * 10.0).round() / 10.0).to_string();
    let bytes = |amount: f64| match amount < 1024.0 {
        true => format!("{amount:.0} B"),
        false => format!("{:.1} KB", amount / 1024.0),
    };
    let mut slower = after
        .times
        .iter()
        .map(|(script, ms)| (script, *before.times.get(script).unwrap_or(&0.0), *ms))
        .filter(|(_, was, ms)| ms - was >= TIME_NOISE.max(was * 0.25))
        .collect::<Vec<_>>();
    slower.sort_by(|a, b| (b.2 - b.1).total_cmp(&(a.2 - a.1)));
    let slower = slower.iter().take(top);
    let (was, is) = (&before.held, &after.held);
    let least_bytes = match more(&was.objects, &is.objects, CONNECTION) >= least_count {
        true => 0.0,
        false => LEAST_BYTES,
    };
    [
        (
            "instances",
            lines(
                &after.instances[0],
                &after.instances[1],
                least_count,
                &count,
            ),
        ),
        (
            "unparentedInstances",
            lines(&was.unparented, &is.unparented, least_count, &count),
        ),
        (
            "luauObjects",
            lines(
                &was.objects,
                &is.objects,
                least_count.max(LEAST_OBJECTS),
                &count,
            ),
        ),
        (
            "scriptMemory",
            lines(
                &was.scripts,
                &is.scripts,
                least_bytes.max(32.0 * runs as f64),
                &bytes,
            ),
        ),
        (
            "scriptMsPerFrame",
            slower
                .map(|(script, was, ms)| format!("{script}: {was:.2} -> {ms:.2}"))
                .collect(),
        ),
    ]
    .into_iter()
    .filter(|(_, lines)| !lines.is_empty())
    .map(|(name, lines)| (name.to_string(), json!(lines)))
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chunk_runs_once_a_frame_and_keeps_its_lines() {
        let lua = mlua::Lua::new();
        let setup = "runs, frames, task = 0, 0, { wait = function() frames += 1 end }";
        lua.load(setup).exec().unwrap();
        lua.load(repeated(20, "runs += 1 return runs -- again"))
            .exec()
            .unwrap();
        let ran: (u64, u64) = lua.load("return runs, frames").eval().unwrap();
        assert_eq!(ran, (20, 20));
        let broken = lua.load(repeated(20, "\nerror('boom')")).exec();
        assert!(broken.unwrap_err().to_string().contains(":2: boom"));
    }

    #[test]
    fn only_what_grew_with_the_runs_is_named() {
        let amounts = |pairs: &[(&str, f64)]| {
            let pairs = pairs
                .iter()
                .map(|(name, amount)| (name.to_string(), *amount));
            pairs.collect::<Amounts>()
        };
        let side = |had: f64, runs: f64| Side {
            server: false,
            heap: PathBuf::new(),
            held: Holdings {
                objects: amounts(&[
                    ("RBXScriptConnection", 40.0 + 2.0 * runs),
                    ("Table", 9e3 + runs / 10.0),
                ]),
                scripts: amounts(&[("Shop:4 open", 2048.0 + 512.0 * runs), ("Core:1", 9e5)]),
                unparented: amounts(&[("Frame held by rows > Shop:4 open", runs)]),
            },
            instances: [had / 2.0, runs / 2.0]
                .map(|parts| amounts(&[("Part in Workspace.Shots", parts)])),
            times: amounts(&[("Shop", 0.02 + runs / 500.0), ("Core", 2.0 + runs / 1e3)]),
        };
        assert_eq!(
            Value::Object(grown(&side(0.0, 0.0), &side(0.0, 100.0), 100, 5)),
            json!({
                "instances": ["Part in Workspace.Shots: 0.5 a run, 50 now"],
                "unparentedInstances": ["Frame held by rows > Shop:4 open: 1 a run, 100 now"],
                "luauObjects": ["RBXScriptConnection: 2 a run, 240 now"],
                "scriptMemory": ["Shop:4 open: 512 B a run, 52.0 KB now"],
                "scriptMsPerFrame": ["Shop: 0.02 -> 0.22"],
            })
        );
        assert!(grown(&side(0.0, 100.0), &side(100.0, 100.0), 100, 5).is_empty());
        assert_eq!(
            Value::Object(grown(&side(0.0, 0.0), &side(0.0, 2.0), 2, 5))["scriptMemory"],
            json!(["Shop:4 open: 512 B a run, 3.0 KB now"])
        );
        // Twenty runs show no less than what comes without them.
        let few = |more: f64| Side {
            held: Holdings {
                objects: amounts(&[("function", 900.0 + more)]),
                scripts: amounts(&[("Animate:1", 7e4 + 580.0 * more)]),
                unparented: Amounts::new(),
            },
            ..side(0.0, 0.0)
        };
        assert!(grown(&few(0.0), &few(10.0), 15, 5).is_empty());
        assert_eq!(
            Value::Object(grown(&few(0.0), &few(15.0), 15, 5)),
            json!({
                "luauObjects": ["function: 1 a run, 915 now"],
                "scriptMemory": ["Animate:1: 580 B a run, 76.9 KB now"],
            })
        );
    }
}
