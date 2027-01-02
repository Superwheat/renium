//! Values read every frame while an input runs: what each did, beside the run
//! of the same call before the edit.
use std::collections::BTreeMap;
use std::sync::Mutex;

use super::*;
use crate::system::LockRecover;

const RUNNER: &str = "inp-sample";
const REMEMBERED: Duration = Duration::from_secs(3 * 3600);
const MOST_REMEMBERED: usize = 50;
const POINTS: f64 = 24.;
const STEPS: [f64; 10] = [0.02, 0.05, 0.1, 0.2, 0.25, 0.5, 1., 2., 5., 10.];

type Run<'a> = &'a dyn Fn(&Value) -> Result<Value>;

/// One run: when each frame was read, in seconds from the first input, what
/// every name was then, and the keys with the time they went down and up.
#[derive(Clone, Default)]
struct Samples {
    times: Vec<f64>,
    series: BTreeMap<String, Vec<Value>>,
    keys: Vec<(String, f64, Option<f64>)>,
}

fn sampler(expressions: &[String]) -> Result<String> {
    let mut reads = String::new();
    for expression in expressions {
        let body = returning_body(expression, "--sample")?;
        reads += &format!(
            "add({}, (function()\n{body}\nend)())\n",
            luau_literal(&json!(expression.trim()))
        );
    }
    Ok(format!(
        "local from, times, series, keys = os.clock(), {{}}, {{}}, {{}}\n\
         state.times, state.series, state.keys = times, series, keys\n\
         local function add(name, value)\n\
         if typeof(value) == 'Vector3' then for _, axis in {{ 'X', 'Y', 'Z' }} do add(name .. '.' .. axis, value[axis]) end return end\n\
         if type(value) == 'table' then for key, item in value do add(tostring(key), item) end return end\n\
         series[name] = series[name] or table.create(#times - 1, 'nil')\n\
         series[name][#times] = if type(value) == 'number' then math.round(value * 1000) / 1000 else tostring(value)\n\
         end\n\
         local function sample()\n\
         table.insert(times, math.round((os.clock() - from) * 1000) / 1000)\n\
         {reads}\
         end\n\
         local input = game:GetService('UserInputService')\n\
         for down, signal in {{ [true] = input.InputBegan, [false] = input.InputEnded }} do\n\
         signal:Connect(function(object)\n\
         local key = if object.KeyCode == Enum.KeyCode.Unknown then object.UserInputType.Name else object.KeyCode.Name\n\
         table.insert(keys, {{ key, os.clock() - from, down }})\n\
         end)\n\
         end\n\
         sample()\n\
         while true do\n\
         game:GetService('RunService').PostSimulation:Wait()\n\
         local ok, problem = pcall(sample)\n\
         if not ok then state.problem = tostring(problem) end\n\
         for _, values in series do if #values < #times then values[#times] = 'nil' end end\n\
         end"
    ))
}

/// Starts reading `expressions` on the client of `run`; an expression that
/// fails at once is an error before anything is sent.
pub(super) fn start(run: Run<'_>, player: Option<&str>, expressions: &[String]) -> Result<()> {
    run(&json!({
        "code": sampler(expressions)?, "player": player, "client": true,
        "detach": RUNNER, "lifetime": 600,
    }))
    .context("Nothing was sent: --sample could not be read")
    .map(drop)
}

/// Ends the reading and says what every name did, with the first run of the
/// same `call` under it.
pub(super) fn finish(
    run: Run<'_>,
    bridge: &BridgeServer,
    player: Option<&str>,
    call: &Value,
) -> Result<Vec<String>> {
    let read = run(&json!({
        "player": player, "client": true, "collect": RUNNER, "stop": true,
    }))?;
    let now = Samples::read(&read["state"]);
    let mut lines = now.told(first_run(bridge, call, &now).as_ref());
    if let Some(problem) = read["state"]["problem"].as_str() {
        lines.push(format!("some frames could not be read: {problem}"));
    }
    Ok(lines)
}

/// The first run of `call` in this Studio, when it was not just now, with the
/// time since. It is kept while the call is used, so a value tuned in several
/// steps is always set against the start.
fn first_run(bridge: &BridgeServer, call: &Value, now: &Samples) -> Option<(Duration, Samples)> {
    static RUNS: Mutex<Vec<(Instant, Instant, String, Samples)>> = Mutex::new(Vec::new());
    let call = format!("{} {call}", edit_runtime(bridge));
    let mut runs = RUNS.lock_recover();
    runs.retain(|(_, used, _, _)| used.elapsed() < REMEMBERED);
    if let Some((began, used, _, samples)) = runs.iter_mut().find(|(_, _, known, _)| *known == call)
    {
        *used = Instant::now();
        return Some((began.elapsed(), samples.clone()));
    }
    if runs.len() == MOST_REMEMBERED {
        runs.remove(0);
    }
    runs.push((Instant::now(), Instant::now(), call, now.clone()));
    None
}

fn short(value: f64) -> String {
    let places = if value.abs() < 10. { 100. } else { 10. };
    let value = (value * places).round() / places;
    format!("{}", if value == 0. { 0. } else { value })
}

impl Samples {
    fn read(state: &Value) -> Self {
        let mut keys = Vec::<(String, f64, Option<f64>)>::new();
        for key in state["keys"].as_array().into_iter().flatten() {
            let (Some(name), Some(at)) = (key[0].as_str(), key[1].as_f64()) else {
                continue;
            };
            let open = keys
                .iter_mut()
                .find(|(held, _, up)| held == name && up.is_none());
            match open {
                Some((_, _, up)) if key[2] == false => *up = Some(at),
                None if key[2] == true => keys.push((name.to_string(), at, None)),
                _ => {}
            }
        }
        let zero = keys.first().map_or(0., |(_, at, _)| *at);
        for (_, down, up) in &mut keys {
            *down -= zero;
            *up = up.map(|at| at - zero);
        }
        let times = state["times"].as_array().into_iter().flatten();
        let times = times
            .filter_map(Value::as_f64)
            .map(|at| at - zero)
            .collect::<Vec<_>>();
        // What was read before the first input counts as one value, the last.
        let skipped = times.iter().filter(|at| **at <= 0.).count().max(1) - 1;
        let named = state["series"].as_object().into_iter().flatten();
        Self {
            series: named
                .filter_map(|(name, values)| {
                    Some((name.clone(), values.as_array()?.get(skipped..)?.to_vec()))
                })
                .collect(),
            times: times[skipped.min(times.len())..].to_vec(),
            keys,
        }
    }

    fn told(&self, before: Option<&(Duration, Samples)>) -> Vec<String> {
        let Some(end) = self.times.last() else {
            return vec!["nothing was read".to_string()];
        };
        let step = STEPS.into_iter().find(|step| end / step <= POINTS);
        let step = step.unwrap_or(30.);
        let held = self.keys.iter().map(|(key, down, up)| match up {
            Some(up) if up - down < 0.15 => format!("{key} at {}", short(*down)),
            Some(up) => format!("{key} {} to {}", short(*down), short(*up)),
            None => format!("{key} from {}", short(*down)),
        });
        let mut lines = vec![format!(
            "{} s, every {step} s from the first input{}{}",
            short(*end),
            if self.keys.is_empty() { "" } else { "; " },
            held.collect::<Vec<_>>().join(", ")
        )];
        for name in self.series.keys() {
            lines.push(format!("{name}: {}", self.line(name, step)));
            if let Some((age, earlier)) = before.filter(|(_, run)| run.series.contains_key(name)) {
                let ago = match age.as_secs() {
                    seconds @ ..60 => format!("{seconds} s"),
                    seconds => format!("{} min", seconds.div_ceil(60)),
                };
                let line = earlier.line(name, step);
                lines.push(format!("  first run, {ago} ago: {line}"));
            }
        }
        lines
    }

    fn line(&self, name: &str, step: f64) -> String {
        let values = &self.series[name];
        let read = (self.times.iter().copied()).zip(values.iter());
        let numbers = read
            .clone()
            .filter_map(|(at, value)| Some((at, value.as_f64()?)))
            .collect::<Vec<_>>();
        let Some((_, last)) = numbers.last() else {
            return Self::changes(read, *self.times.last().unwrap_or(&0.));
        };
        let by = |a: &&(f64, f64), b: &&(f64, f64)| a.1.total_cmp(&b.1);
        let high = numbers.iter().rev().max_by(by).unwrap_or(&numbers[0]);
        let low = numbers.iter().rev().min_by(by).unwrap_or(&numbers[0]);
        if short(high.1) == short(low.1) {
            return format!("always {}", short(*last));
        }
        let mut rows = Vec::new();
        let mut index = 0;
        while let Some((at, value)) = numbers.get(index) {
            rows.push(short(*value));
            let next = (at.max(0.) / step + 1e-6).floor() * step + step;
            index += numbers[index..]
                .iter()
                .take_while(|(at, _)| *at < next - 1e-6)
                .count();
        }
        format!(
            "highest {} at {} s, lowest {} at {} s, end {}; {}",
            short(high.1),
            short(high.0.max(0.)),
            short(low.1),
            short(low.0.max(0.)),
            short(*last),
            rows.join(" ")
        )
    }

    /// A state or a condition: when it changed, and how long it held in all.
    fn changes<'a>(read: impl Iterator<Item = (f64, &'a Value)>, end: f64) -> String {
        let mut said = Vec::<(f64, &str)>::new();
        for (at, value) in read {
            let value = value.as_str().unwrap_or("nil");
            if said.last().is_none_or(|(_, last)| *last != value) {
                said.push((at.max(0.), value));
            }
        }
        if let [(_, only)] = said[..] {
            return format!("always {only}");
        }
        let mut held = 0.;
        for (index, (at, value)) in said.iter().enumerate() {
            let until = said.get(index + 1).map_or(end, |(next, _)| *next);
            held += if *value == "true" { until - at } else { 0. };
        }
        let mut text = said
            .iter()
            .map(|(at, value)| format!("{value} {}", short(*at)))
            .collect::<Vec<_>>()
            .join(", ");
        if held > 0. {
            text += &format!(" s; true for {} s", short(held));
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_is_told_beside_the_first_one_at_the_same_times() {
        let run = |top: f64| {
            let frames = (0..=250).map(|frame| f64::from(frame) / 50.);
            let speed = |at: f64| (at - 1.).clamp(0., 2.) * top / 2.;
            json!({
                "times": frames.clone().collect::<Vec<_>>(),
                "series": {
                    "speed": frames.clone().map(speed).collect::<Vec<_>>(),
                    "fast": frames.clone().map(|at| (speed(at) > 5.).to_string()).collect::<Vec<_>>(),
                    "grip": frames.clone().map(|_| 0.8).collect::<Vec<_>>(),
                    "held": frames.map(|_| "true").collect::<Vec<_>>(),
                },
                "keys": [["W", 1.0, true], ["Space", 2.0, true], ["Space", 2.05, false], ["W", 4.5, false]],
            })
        };
        let now = Samples::read(&run(20.));
        let mut before = (Duration::from_secs(90), Samples::read(&run(10.)));
        before
            .1
            .series
            .retain(|name, _| !["grip", "held"].contains(&name.as_str()));
        assert_eq!(
            now.told(Some(&before)),
            [
                "4 s, every 0.2 s from the first input; W 0 to 3.5, Space at 1",
                "fast: false 0, true 0.52 s; true for 3.48 s",
                "  first run, 2 min ago: false 0, true 1.02 s; true for 2.98 s",
                "grip: always 0.8",
                "held: always true",
                "speed: highest 20 at 2 s, lowest 0 at 0 s, end 20; 0 2 4 6 8 10 12 14 16 18 20 20 20 20 20 20 20 20 20 20 20",
                "  first run, 2 min ago: highest 10 at 2 s, lowest 0 at 0 s, end 10; 0 1 2 3 4 5 6 7 8 9 10 10 10 10 10 10 10 10 10 10 10",
            ]
        );
    }

    #[test]
    fn a_call_is_set_against_its_first_run_in_this_studio() {
        use std::cell::RefCell;
        let bridge = crate::studio::bridge::routing_tests::fixture();
        let asked = RefCell::new(Vec::new());
        let speed = |speed: f64, call: &str| {
            let run = |parameters: &Value| {
                asked.borrow_mut().push(parameters.clone());
                Ok(json!({"state": {
                    "times": [0.0, 1.0], "series": {"speed": [speed, speed]}, "problem": "no root",
                }}))
            };
            finish(
                &run,
                &bridge,
                Some("1"),
                &json!(["a_call_is_set_against", call]),
            )
            .unwrap()
        };
        let first = speed(10.0, "hold W");
        assert_eq!(
            first[1..],
            ["speed: always 10", "some frames could not be read: no root"]
        );
        assert_eq!(speed(99.0, "hold S").len(), 3, "another call");
        for now in [20.0, 30.0] {
            let later = speed(now, "hold W");
            assert_eq!(later[1], format!("speed: always {now}"));
            assert!(
                later[2].starts_with("  first run, ") && later[2].ends_with(" ago: always 10"),
                "{later:?}"
            );
        }
        assert!(asked.borrow().iter().all(|asked| asked["collect"] == RUNNER
            && asked["stop"] == true
            && asked["player"] == "1"));

        let sent = RefCell::new(Value::Null);
        let run = |parameters: &Value| {
            sent.replace(parameters.clone());
            bail!("speed is not a number")
        };
        let told = start(&run, Some("1"), &["hum(me).WalkSpeed".to_string()]).unwrap_err();
        assert!(told.to_string().starts_with("Nothing was sent"), "{told}");
        let sent = sent.take();
        assert_eq!(
            [&sent["detach"], &sent["client"]],
            [&json!(RUNNER), &json!(true)]
        );
        assert!(sent["code"].as_str().unwrap().contains("hum(me).WalkSpeed"));
    }

    #[test]
    fn a_sampler_is_valid_luau_for_expressions_tables_and_chunks() {
        for written in [
            "root(me).Position.Y",
            "{ speed = root(me).AssemblyLinearVelocity.Magnitude, slip = 2 }",
            "local r = root(me) return r.Position",
        ] {
            validate_luau_syntax(&sampler(&[written.to_string(), "1".to_string()]).unwrap())
                .unwrap();
        }
    }
}
