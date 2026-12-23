use super::*;
use std::collections::{BTreeMap, HashSet};

#[derive(Args, Default, Clone)]
pub(in crate::cloud) struct Options {
    #[arg(
        long,
        value_delimiter = ',',
        help = "Data get: select dotted value fields"
    )]
    pub(super) select: Vec<String>,
    #[arg(
        long,
        value_delimiter = ',',
        help = "Data get: sum counters under each field (* for the whole value)"
    )]
    pub(super) sum: Vec<String>,
    #[arg(
        long,
        value_delimiter = ',',
        help = "Group pipe-delimited counter keys by 1-based positions, or metrics by day or hour"
    )]
    pub(super) group_by: Vec<String>,
    #[arg(long, help = "Keep complete data entries with selected fields or sums")]
    pub(super) raw: bool,
    #[arg(long, help = "Show labeled metric series as time/value pairs")]
    pub(super) compact: bool,
    #[arg(long, help = "Skip zero-only metric series")]
    pub(super) nonzero: bool,
    #[arg(long, help = "Show only metric summaries")]
    pub(super) summary: bool,
    #[arg(
        long,
        help = "Forecast an explicit universe migration without restarting servers"
    )]
    pub(in crate::cloud) preview: bool,
}

impl Options {
    pub(super) fn reduce(&self) -> bool {
        !self.select.is_empty() || !self.sum.is_empty() || !self.group_by.is_empty() || self.raw
    }
}

fn expand(keys: &[String]) -> Result<Vec<String>> {
    let mut expanded = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |key: String| -> Result<()> {
        if seen.insert(key.clone()) {
            expanded.push(key);
        }
        anyhow::ensure!(
            expanded.len() <= 4096,
            "Use at most 4096 keys per `rbx oc data get`"
        );
        Ok(())
    };
    for key in keys {
        if let Some((prefix, range)) = key.split_once('{')
            && let Some((range, suffix)) = range.split_once('}')
            && let Some((lo, hi)) = range.split_once("..")
        {
            let width = if lo.starts_with('0') { lo.len() } else { 0 };
            let (lo, hi) = (lo.parse::<u64>()?, hi.parse::<u64>()?);
            anyhow::ensure!(
                hi >= lo && hi - lo < 4096 && width <= 32,
                "Use an ascending key range like `rbx oc data get STORE 'key{{0..15}}'`"
            );
            for i in lo..=hi {
                push(format!("{prefix}{i:0width$}{suffix}"))?;
            }
        } else {
            push(key.clone())?;
        }
    }
    Ok(expanded)
}

/// A field of an entry's value, or of the entry as `data get` prints it
/// (`value.Coins`, `revisionCreateTime`).
fn field<'a>(entry: &'a Value, path: &str) -> Option<&'a Value> {
    let value = &entry["value"];
    if path == "*" {
        return Some(value);
    }
    let within = |start| path.split('.').try_fold(start, |v: &Value, p| v.get(p));
    within(value).or_else(|| within(entry))
}

/// What an entry holds where a path leaves it.
fn nearest(entry: &Value, path: &str) -> String {
    const SHOWN: usize = 40;
    let mut at = &entry["value"];
    let mut place = "The value".to_string();
    let path = path.strip_prefix("value.").unwrap_or(path);
    for part in path.split('.') {
        let Some(next) = at.get(part) else { break };
        (at, place) = (next, part.to_string());
    }
    let Some(fields) = at.as_object().filter(|fields| !fields.is_empty()) else {
        return format!("{place} has no fields");
    };
    let more = if fields.len() > SHOWN { ", …" } else { "" };
    let fields = fields.keys().take(SHOWN).map(String::as_str);
    format!(
        "{place} has {}{more}",
        fields.collect::<Vec<_>>().join(", ")
    )
}

fn add_counters(value: &Value, prefix: &str, groups: &[usize], out: &mut BTreeMap<String, f64>) {
    if let Some(n) = value.as_f64() {
        *out.entry(prefix.to_string()).or_default() += n;
    } else if let Some(map) = value.as_object() {
        for (k, v) in map {
            let group = if groups.is_empty() {
                k.clone()
            } else {
                let pieces = k.split('|').collect::<Vec<_>>();
                groups
                    .iter()
                    .map(|&i| pieces.get(i - 1).copied().unwrap_or("?"))
                    .collect::<Vec<_>>()
                    .join("|")
            };
            add_counters(v, &format!("{prefix}.{group}"), groups, out);
        }
    }
}

pub(super) fn bulk(access: &Access, mut args: RouteArgs) -> Result<Value> {
    anyhow::ensure!(args.values.len() >= 2, "Use `rbx oc data get STORE KEY...`");
    let keys = expand(&args.values[1..])?;
    let output = args.output.take();
    let options = &args.analysis;
    let groups = options
        .group_by
        .iter()
        .map(|v| {
            v.parse::<usize>()
                .ok()
                .filter(|n| *n > 0)
                .context("Use `rbx oc data get STORE KEY... --sum FIELD --group-by 1,2`")
        })
        .collect::<Result<Vec<_>>>()?;
    anyhow::ensure!(
        groups.is_empty() || !options.sum.is_empty(),
        "--group-by needs --sum FIELD with `rbx oc data get`"
    );
    let mut found = Map::new();
    let mut missing = Vec::new();
    let mut errors = Map::new();
    let mut totals = BTreeMap::new();
    let mut unmatched = options
        .select
        .iter()
        .chain(&options.sum)
        .map(|path| (path, None))
        .collect::<BTreeMap<_, _>>();
    let mut count = 0;
    let get = |key: &String| {
        let mut one = args.clone();
        one.values.truncate(1);
        one.values.push(key.clone());
        let request = build_request("data", access.identity, one)?;
        access.send(request)
    };
    for (key, response) in crate::cloud::read_many(4, &keys, get) {
        match response {
            Ok(mut response) => {
                count += 1;
                let entry = response["body"].take();
                unmatched.retain(|path, near| {
                    near.get_or_insert_with(|| nearest(&entry, path));
                    field(&entry, path).is_none()
                });
                for path in &options.sum {
                    if let Some(v) = field(&entry, path) {
                        add_counters(v, path, &groups, &mut totals);
                    }
                }
                if options.raw || options.select.is_empty() && options.sum.is_empty() {
                    found.insert(key.clone(), entry);
                } else if !options.select.is_empty() {
                    found.insert(
                        key.clone(),
                        options
                            .select
                            .iter()
                            .map(|p| (p.clone(), field(&entry, p).cloned().unwrap_or_default()))
                            .collect(),
                    );
                }
            }
            Err(e) if e.to_string().contains("HTTP 404") => missing.push(key),
            Err(e) => {
                errors.insert(key.clone(), json!(format!("{e:#}")));
            }
        }
    }
    if count == 0
        && missing.is_empty()
        && let Some(error) = errors.values().next().and_then(Value::as_str)
    {
        bail!("None of the {} keys could be read: {error}", keys.len());
    }
    unmatched.retain(|_, near| near.is_some());
    let body = json!({"requested":keys.len(),"found":count,"entries":found,"sums":totals,"missing":missing,"errors":errors,"notInAnyEntry":unmatched});
    match output {
        Some(path) => write_output(&path, &body, false),
        None => Ok(body),
    }
}

pub(super) fn metrics(mut body: Value, metric: Option<String>, options: &Options) -> Value {
    let Some(series) = body
        .pointer_mut("/response/values")
        .and_then(Value::as_array_mut)
    else {
        return body;
    };
    let mut rows = Vec::new();
    let width = match options.group_by.first().map(String::as_str) {
        Some("day") => 10,
        Some("hour") => 13,
        _ => usize::MAX,
    };
    for (index, row) in series.iter_mut().enumerate() {
        let mut points = BTreeMap::<String, f64>::new();
        let data = row["dataPoints"].take();
        let mut nonzero = false;
        for point in data.as_array().into_iter().flatten() {
            if let (Some(t), Some(n)) = (point["time"].as_str(), point["value"].as_f64()) {
                nonzero |= n != 0.;
                *points
                    .entry(t.get(..width).unwrap_or(t).into())
                    .or_default() += n;
            }
        }
        if options.nonzero && !nonzero {
            continue;
        }
        if let Some(labels) = row.as_object_mut() {
            labels.remove("dataPoints");
        }
        let mut result = json!({"index":index,"labels":row,"count":points.len(),"sum":points.values().sum::<f64>()});
        if !options.summary {
            result["points"] = json!(points);
        }
        rows.push(result);
    }
    json!({"metric":metric,"path":body["path"],"series":rows})
}

#[test]
fn ranges_and_grouped_counter_sums() {
    assert_eq!(
        expand(&["k{08..10}".into(), "k10".into()]).unwrap(),
        ["k08", "k09", "k10"]
    );
    assert!(expand(&["{9..3}".into()]).is_err());
    let mut sums = BTreeMap::new();
    add_counters(&json!({"mobile|a":2,"mobile|b":3}), "e", &[1], &mut sums);
    assert_eq!(sums["e.mobile"], 5.);
}

#[test]
fn fields_are_found_as_they_are_printed_and_a_wrong_one_names_the_others() {
    let entry = json!({"id": "7", "value": {"Data": {"BETA": true, "Cash": 5}}});
    for (path, found) in [
        ("Data.Cash", json!(5)),
        ("value.Data.Cash", json!(5)),
        ("id", json!("7")),
        ("*", entry["value"].clone()),
    ] {
        assert_eq!(field(&entry, path), Some(&found), "{path}");
    }
    for (path, near) in [
        ("Coins", "The value has Data"),
        ("value.Data.Coins", "Data has BETA, Cash"),
        ("Data.Cash.Coins", "Cash has no fields"),
    ] {
        assert_eq!(field(&entry, path), None);
        assert_eq!(nearest(&entry, path), near);
    }
}

#[test]
fn metric_paths_and_zero_series() {
    let input = json!({"done":false,"path":"v1/universes/1/operations/metrics/op"});
    assert_eq!(
        async_poll_path(find_route("analytics", "metrics").unwrap(), &input)
            .unwrap()
            .0,
        "/analytics-query-api/v1/universes/1/operations/metrics/op"
    );
    let output = metrics(
        json!({"response":{"values":[{"dataPoints":[{"time":"t","value":0}]},{"dataPoints":[{"time":"t","value":3}]}]}}),
        None,
        &Options {
            nonzero: true,
            ..Default::default()
        },
    );
    assert_eq!(output["series"][0]["sum"], 3.);
    assert_eq!(output["series"].as_array().unwrap().len(), 1);
}
