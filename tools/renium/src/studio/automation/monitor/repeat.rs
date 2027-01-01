//! `rbx perf --repeat`: what of the game grew with the runs of a chunk.
use super::super::heap::{self, Amounts, Holdings};
use super::*;

pub(super) const INSTANCES: &str = include_str!("instances.luau");
const RUNS: std::ops::RangeInclusive<u64> = 2..=2000;
/// The most runs before the first look: they fill what the game keeps once.
const FIRST_RUNS: u64 = 5;
/// What of a run at least stays behind of a thing that is worth a word.
const LEAST_A_RUN: f64 = 0.25;
/// How much either half of the runs leaves at least of what grows with them:
/// instances and connections, other objects, and bytes. Those last two come
/// from the game's own scripts too.
const LEAST: f64 = 3.0;
const LEAST_OBJECTS: f64 = 8.0;
const LEAST_BYTES: f64 = 3.0 * 1024.0;
const CONNECTION: &str = "RBXScriptConnection";
/// The smallest table that a run can leave behind, in bytes.
const TABLE: f64 = 32.0;
/// How long what the runs started may take to end by itself before the scripts
/// are measured; what is there is counted after that.
const SETTLE: Duration = Duration::from_secs(1);
const MEASURED_SECONDS: f64 = 1.0;
/// Milliseconds a frame that a script's time changes by without a reason, and
/// the share of what it took.
const TIME_NOISE: [f64; 2] = [0.05, 0.125];

/// A look at the game: before the runs, after half of them and after all.
#[derive(Clone, Copy, PartialEq)]
enum Look {
    First,
    Half,
    Last,
}

/// What one side of a Play holds, and what its scripts take a frame.
#[derive(Default)]
struct Side {
    heap: PathBuf,
    held: Holdings,
    /// How many there were at each look, of what grew; told at the last.
    instances: [Amounts; 3],
    times: Amounts,
}

/// How often to run `code`, if it can be.
pub(super) fn runs(args: &MonitorArgs, runs: &str, code: &str) -> Result<u64> {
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
    Ok(runs)
}

pub(super) fn command(args: &MonitorArgs, runs: u64, code: &str) -> Result<Value> {
    let first = FIRST_RUNS.min(runs / 3);
    let first = first + (runs - first) % 2;
    let half = (runs - first) / 2;
    let timeout = half as f64 + 30.0;
    let lifetime = (timeout * 3.0).min(MAX_RUN_SECONDS);
    let parameters = json!({"code": repeated(code), "detach": "perf-repeat", "lifetime": lifetime});
    run_with(args, args.server, parameters)?;
    let mut seconds = 0.0;
    let mut looks = Vec::new();
    for (runs, look) in [(first, Look::First), (half, Look::Half), (half, Look::Last)] {
        let started = Instant::now();
        let code = format!("shared.reniumRepeated:Invoke({runs})");
        run(args, args.server, &code, timeout)?;
        if look != Look::First {
            seconds += started.elapsed().as_secs_f64();
        }
        looks.push(sides(args, look)?);
    }
    let seconds = (seconds * 10.0).round() / 10.0;
    let mut result = json!({"runs": runs, "measured": half * 2, "seconds": seconds});
    for (index, side) in ["server", "client"].iter().enumerate().take(looks[0].len()) {
        let looks = [&looks[0][index], &looks[1][index], &looks[2][index]];
        result[side] = match grown(looks, half, args.top.unwrap_or(5)) {
            grown if grown.is_empty() => json!("nothing grew with the runs"),
            mut grown => {
                grown.insert("heap".into(), json!(looks[2].heap));
                Value::Object(grown)
            }
        };
    }
    Ok(result)
}

/// What the runs connect and start belongs to the script that holds this, and
/// stays with it for the looks.
fn repeated(code: &str) -> String {
    format!(
        "(function(run) local repeated = Instance.new('BindableFunction') \
         repeated.OnInvoke = function(runs) for _ = 1, runs do run() task.wait() end end \
         shared.reniumRepeated = repeated end)(function() {code}\nend)"
    )
}

/// Looks at the server and, in the Play of a client, at that one.
fn sides(args: &MonitorArgs, look: Look) -> Result<Vec<Side>> {
    thread::sleep(SETTLE);
    let servers = if args.player.is_some() {
        &[true, false][..]
    } else {
        &[true]
    };
    servers
        .par_iter()
        .map(|server| side(args, *server, look))
        .collect()
}

/// How long each script takes a frame.
fn times(args: &MonitorArgs, server: bool) -> Result<Amounts> {
    let mut parameters = Parameters {
        action: "start".into(),
        seconds: Some(MEASURED_SECONDS),
        top: args.top,
        player: args.player.clone().filter(|_| !server),
        server,
        draw: Some(false),
        scripts_only: true,
        ..Default::default()
    };
    let started = ask(&args.bridge, &parameters)?;
    thread::sleep(Duration::from_secs_f64(MEASURED_SECONDS));
    parameters.action = "stop".into();
    parameters.seconds = None;
    parameters.capture_id = started["captureId"].as_str().map(str::to_owned);
    let measured = ask(&args.bridge, &parameters)?;
    let scripts = measured["scripts"].as_array().into_iter().flatten();
    Ok(scripts
        .filter_map(|script| Some((script["script"].as_str()?.into(), script["ms"].as_f64()?)))
        .collect())
}

fn side(args: &MonitorArgs, server: bool, look: Look) -> Result<Side> {
    let times = times(args, server)?;
    let target = if server { "server" } else { "client" };
    let count = || -> Result<[Amounts; 3]> {
        let code = format!("local LOOK = {} {INSTANCES}", look as u8 + 1);
        let mut counts = returned_value(&run(args, server, &code, 30.0)?);
        Ok(["was", "half", "now"]
            .map(|look| serde_json::from_value(counts[look].take()).unwrap_or_default()))
    };
    // The game keeps the counts between the looks, and every heap holds them.
    let first = (look == Look::First).then(count).transpose()?;
    let heap = captures::new_file(target, "json")?;
    ask(
        &args.bridge,
        &Parameters {
            action: "heap".into(),
            top: args.top,
            player: args.player.clone().filter(|_| !server),
            server,
            target: Some(target.into()),
            output_path: Some(heap.clone()),
            ..Default::default()
        },
    )?;
    let instances = first.map_or_else(count, Ok)?;
    let held = heap::holdings(&heap)?;
    if look != Look::Last {
        fs::remove_file(&heap)?;
    }
    Ok(Side {
        held,
        heap,
        instances,
        times,
    })
}

/// Whether something grew in both halves of the runs alike, by `least` in each.
fn steady([was, half, now]: [f64; 3], least: f64) -> bool {
    half - was >= least && now - half >= least.max((half - was) / 2.0)
}

/// What grew with the runs, in both halves of them alike; what did not go on,
/// as a pool that fills once, is told beside it.
fn grown(looks: [&Side; 3], half: u64, top: usize) -> Map<String, Value> {
    let runs = (half * 2) as f64;
    let count = |amount: f64| ((amount * 100.0).round() / 100.0).to_string();
    let bytes = |amount: f64| match amount.abs() < 1024.0 {
        true => format!("{amount:.0} B"),
        false => format!("{:.1} KB", amount / 1024.0),
    };
    let mut uneven = Vec::new();
    let connections = |look: &Side| look.held.objects.get(CONNECTION).copied();
    let connections = looks.map(|look| connections(look).unwrap_or(0.0));
    let least = LEAST.min(LEAST_A_RUN * half as f64);
    let mut named = |looks: [&Amounts; 3], others: f64, shown: &dyn Fn(f64) -> String| {
        let [mut grown, mut stopped] = [const { Vec::new() }; 2];
        for name in looks[2].keys() {
            let amounts = looks.map(|look| *look.get(name).unwrap_or(&0.0));
            let [was, half, now] = amounts;
            let more = now - was;
            let least = if name == CONNECTION { least } else { others };
            if steady(amounts, least) {
                let line = format!("{name}: {} a run, {} now", shown(more / runs), shown(now));
                grown.push((more, line));
            } else if more >= (LEAST_A_RUN * runs).max(others * 2.0) {
                let [first, second, now] = [half - was, now - half, now].map(shown);
                stopped.push((more, format!("{name}: {first} more in the first half of the runs, {second} in the second, {now} now")));
            }
        }
        let [grown, stopped] = [grown, stopped].map(|lines| largest(lines, top));
        uneven.extend(stopped);
        grown
    };
    let instances = named(looks[2].instances.each_ref(), least, &count);
    let held = looks.map(|look| &look.held);
    let unparented = named(held.map(|held| &held.unparented), least, &count);
    let luau = named(held.map(|held| &held.objects), LEAST_OBJECTS, &count);
    // Where connections stay, what they hold is no noise.
    let least_bytes = match steady(connections, least) {
        true => TABLE * half as f64,
        false => LEAST_BYTES.max(TABLE * half as f64),
    };
    let scripts = named(held.map(|held| &held.scripts), least_bytes, &bytes);
    let slower = looks[2].times.keys().filter_map(|script| {
        let times = looks.map(|look| *look.times.get(script).unwrap_or(&0.0));
        let [was, _, now] = times;
        steady(times, TIME_NOISE[0].max(was * TIME_NOISE[1]))
            .then(|| (now - was, format!("{script}: {was:.2} -> {now:.2}")))
    });
    [
        ("instances", instances),
        ("unparentedInstances", unparented),
        ("luauObjects", luau),
        ("scriptMemory", scripts),
        ("scriptMsPerFrame", largest(slower.collect(), top)),
        ("grewUnevenly", uneven),
    ]
    .into_iter()
    .filter(|(_, lines)| !lines.is_empty())
    .map(|(name, lines)| (name.to_string(), json!(lines)))
    .collect()
}

fn largest(mut lines: Vec<(f64, String)>, top: usize) -> Vec<String> {
    lines.sort_by(|a, b| b.0.total_cmp(&a.0));
    lines.into_iter().take(top).map(|(_, line)| line).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chunk_runs_once_a_frame_and_keeps_its_lines() {
        let lua = mlua::Lua::new();
        let setup = "ran, frames, shared, task = 0, 0, {}, { wait = function() frames += 1 end } \
                     Instance = { new = function() return {} end }";
        lua.load(setup).exec().unwrap();
        let runs = |code| {
            lua.load(repeated(code)).exec().unwrap();
            lua.load("shared.reniumRepeated.OnInvoke(20)").exec()
        };
        runs("ran += 1 return ran -- again").unwrap();
        let ran: (u64, u64) = lua.load("return ran, frames").eval().unwrap();
        assert_eq!(ran, (20, 20));
        let broken = runs("\nerror('boom')");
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
        let told =
            |runs: u64, looks: [Side; 3]| Value::Object(grown(looks.each_ref(), runs / 2, 5));
        // A pool of 60 fills up, and one run in five leaves a table.
        let side = |runs: f64| Side {
            held: Holdings {
                objects: amounts(&[
                    ("RBXScriptConnection", 40.0 + 2.0 * runs),
                    ("Table", 9e3 + runs / 5.0),
                    ("Thread", 7.0 + runs / 50.0),
                ]),
                scripts: amounts(&[("Shop:4 open", 2048.0 + 512.0 * runs), ("Core:1", 9e5)]),
                unparented: amounts(&[("Frame held by rows > Shop:4 open", runs)]),
            },
            instances: [0.0, runs / 2.0, runs].map(|runs: f64| {
                amounts(&[
                    ("Part in Workspace.Shots", runs / 2.0),
                    ("Part in Workspace.Pool", 5.0 + runs.min(55.0)),
                ])
            }),
            times: amounts(&[("Shop", 0.02 + runs / 500.0), ("Core", 2.0 + runs / 1e3)]),
            ..Default::default()
        };
        assert_eq!(
            told(100, [side(0.0), side(50.0), side(100.0)]),
            json!({
                "instances": ["Part in Workspace.Shots: 0.5 a run, 50 now"],
                "unparentedInstances": ["Frame held by rows > Shop:4 open: 1 a run, 100 now"],
                "luauObjects": ["RBXScriptConnection: 2 a run, 240 now", "Table: 0.2 a run, 9020 now"],
                "scriptMemory": ["Shop:4 open: 512 B a run, 52.0 KB now"],
                "scriptMsPerFrame": ["Shop: 0.02 -> 0.22"],
                "grewUnevenly": ["Part in Workspace.Pool: 50 more in the first half of the runs, 5 in the second, 60 now"],
            })
        );
        let two = told(2, [side(0.0), side(1.0), side(2.0)]);
        assert_eq!(
            two["instances"][1],
            "Part in Workspace.Shots: 0.5 a run, 1 now"
        );
        assert_eq!(
            two["scriptMemory"],
            json!(["Shop:4 open: 512 B a run, 3.0 KB now"])
        );
        // The game's own scripts come to this much without the runs.
        let other = |more: f64| Side {
            held: Holdings {
                objects: amounts(&[("function", 900.0 + more)]),
                scripts: amounts(&[("Animate:1", 7e4 + 580.0 * more)]),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(told(10, [0.0, 5.0, 10.0].map(other)), json!({}));
        assert_eq!(
            told(10, [0.0, 10.0, 20.0].map(other)),
            json!({
                "luauObjects": ["function: 2 a run, 920 now"],
                "scriptMemory": ["Animate:1: 1.1 KB a run, 79.7 KB now"],
            })
        );
    }
}
