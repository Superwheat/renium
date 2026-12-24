use super::*;
use serde::Deserialize;
use std::collections::BTreeMap;

const TOP_ENTRIES: usize = 5;

/// Writes the Luau heap report a play runtime returned and summarises it:
/// the largest memory categories, tags and scripts, and the Instances that
/// left the DataModel but are still referenced from Luau, each kind with the
/// path to the script that keeps it alive.
pub(super) fn save_report(
    path: &Path,
    bytes: &[u8],
    target: Option<&str>,
    top: Option<usize>,
) -> Result<Value> {
    let report: Snapshot =
        serde_json::from_slice(bytes).context("Invalid Luau heap report from Studio")?;
    let path = std::path::absolute(path)?;
    crate::system::files::atomic_write_file(&path, bytes)?;
    Ok(json!({
        "ok": true,
        "path": path,
        "target": target,
        "summary": summarize(report, top.unwrap_or(TOP_ENTRIES)),
        "hint": "unparentedInstanceReferences are Instances outside the DataModel that Luau still holds; heldBy leads from the table field to the script that keeps them. The file has every path (Refs) and the whole graph (Report.Graph); --top N lists more",
    }))
}

/// How much there is of each thing, by its name.
pub(super) type Amounts = BTreeMap<String, f64>;

/// What a saved report holds, to be set against another one.
#[derive(Default)]
pub(super) struct Holdings {
    pub(super) objects: Amounts,
    pub(super) scripts: Amounts,
    pub(super) unparented: Amounts,
}

pub(super) fn holdings(path: &Path) -> Result<Holdings> {
    let Snapshot { report, refs } = serde_json::from_slice(&fs::read(path)?)?;
    let sums = |entries: Vec<(String, u64)>| {
        let mut sums = Amounts::new();
        for (name, amount) in entries {
            *sums.entry(name).or_default() += amount as f64;
        }
        sums
    };
    let objects = [&report.tag_breakdown, &report.userdata_breakdown]
        .into_iter()
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|entry| Some((entry["Name"].as_str()?.into(), entry["Count"].as_u64()?)));
    let scripts = report.graph.children.into_iter().filter_map(|script| {
        (!of_renium(&script.name)).then(|| (script.label(), script.total_size))
    });
    let unparented = held(refs).0.into_iter().map(|held| {
        let name = format!("{} held by {}", held.name, held.path.join(" > "));
        (name, held.instances)
    });
    Ok(Holdings {
        objects: sums(objects.collect()),
        scripts: sums(scripts.collect()),
        unparented: sums(unparented.collect()),
    })
}

// Only materialize the levels the summary uses. serde_json skips unknown
// fields iteratively, including arbitrarily deep descendants of each script.
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Snapshot {
    report: Report,
    refs: References,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct Report {
    memcat_breakdown: Value,
    tag_breakdown: Value,
    userdata_breakdown: Value,
    graph: Graph,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct Graph {
    total_size: Value,
    children: Vec<Script>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Script {
    name: String,
    total_size: u64,
}

impl Script {
    fn label(&self) -> String {
        script_label(&self.name).unwrap_or_else(|| self.name.clone())
    }
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct References {
    version: Option<u64>,
    roots: Vec<Reference>,
    unparented_references: Vec<Reference>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct Reference {
    name: String,
    count: u64,
    instances: u64,
    paths: Vec<Vec<String>>,
}

/// Unparented Instances of one name that the same script holds.
struct Held {
    name: String,
    count: u64,
    instances: u64,
    path: Vec<String>,
}

fn summarize(snapshot: Snapshot, top: usize) -> Value {
    let Snapshot { report, refs } = snapshot;
    let (own, mut scripts): (Vec<_>, Vec<_>) = report
        .graph
        .children
        .into_iter()
        .partition(|script| of_renium(&script.name));
    scripts.sort_by_key(|s| std::cmp::Reverse(s.total_size));
    let scripts: Vec<_> = scripts
        .iter()
        .take(top)
        .map(|s| json!({"name": s.label(), "totalSize": s.total_size}))
        .collect();
    let (held, held_by_chunks) = held(refs);
    let references: Vec<_> = held
        .iter()
        .take(top)
        .map(|r| json!({"name": r.name, "count": r.count, "instances": r.instances, "heldBy": r.path.join(" > ")}))
        .collect();
    let mut summary = json!({
        "luauBytes": report.graph.total_size,
        "memoryCategories": top_stats(&report.memcat_breakdown, top),
        "objectTags": top_stats(&report.tag_breakdown, top),
        "userdata": top_stats(&report.userdata_breakdown, top),
        "largestScripts": scripts,
        "unparentedInstances": held.iter().map(|group| group.instances).sum::<u64>(),
        "unparentedInstanceReferences": references,
    });
    if !own.is_empty() || held_by_chunks > 0 {
        summary["leftOut"] = json!(format!(
            "chunks rbx ran: {} bytes, {held_by_chunks} instances held",
            own.iter().map(|script| script.total_size).sum::<u64>()
        ));
    }
    summary
}

/// The unparented Instances of a report by who holds them, most first, and how
/// many only chunks rbx ran hold.
fn held(refs: References) -> (Vec<Held>, u64) {
    // Version 2 can list unparented Instances in Roots instead.
    let mut entries =
        if refs.unparented_references.is_empty() && refs.version.is_none_or(|v| v >= 2) {
            refs.roots
        } else {
            refs.unparented_references
        };
    entries.sort_by_key(|r| std::cmp::Reverse(r.instances));
    let mut held: Vec<Held> = Vec::new();
    let mut held_by_chunks = 0;
    for entry in entries {
        let path = match entry.paths.iter().find_map(|path| held_by(path)) {
            Some(path) => path,
            None if entry.paths.is_empty() => Vec::new(),
            None => {
                held_by_chunks += entry.instances;
                continue;
            }
        };
        match held
            .iter_mut()
            .find(|group| group.name == entry.name && group.path.last() == path.last())
        {
            Some(group) => {
                group.count += entry.count;
                group.instances += entry.instances;
            }
            None => held.push(Held {
                name: entry.name,
                count: entry.count,
                instances: entry.instances,
                path,
            }),
        }
    }
    held.sort_by_key(|group| std::cmp::Reverse(group.instances));
    (held, held_by_chunks)
}

/// Whether a name in the report is of a script Renium put into the running game.
fn of_renium(name: &str) -> bool {
    name.contains(".__Renium")
}

/// `ServerScriptService.Core:21 step` for the report's `step:21 =ServerScriptService.Core`.
fn script_label(name: &str) -> Option<String> {
    let (function, script) = name.split_once(" =")?;
    let (function, line) = function.rsplit_once(':')?;
    let function = function.rsplit(' ').next().unwrap_or(function);
    Some(match function {
        "unnamed" => format!("{script}:{line}"),
        _ => format!("{script}:{line} {function}"),
    })
}

/// A path from an Instance up to the first script in it. A chunk rbx ran is no
/// holder: through one the path ends at the game's shared table, or is None.
fn held_by(path: &[String]) -> Option<Vec<String>> {
    let mut labels: Vec<String> = Vec::new();
    for step in path {
        if of_renium(step) {
            let shared = |label: &String| label == "shared" || label == "_G";
            return labels.iter().any(shared).then_some(labels);
        }
        let step = step.strip_prefix("from ").unwrap_or(step);
        if let Some(script) = step.split('\'').nth(1).and_then(script_label) {
            labels.push(script);
            break;
        }
        if step.starts_with("upvalue field") {
            continue;
        }
        let field = step
            .strip_prefix("table field '")
            .and_then(|field| field.strip_suffix('\''));
        labels.push(field.unwrap_or(step).to_string());
    }
    Some(labels)
}

fn top_stats(entries: &Value, top: usize) -> Vec<Value> {
    let mut entries: Vec<_> = entries.as_array().into_iter().flatten().collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry["Size"].as_u64().unwrap_or(0)));
    entries
        .into_iter()
        .take(top)
        .map(|entry| json!({"name": entry["Name"], "size": entry["Size"], "count": entry["Count"]}))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: &str = r#"{"Report":{"Version":1,
        "TagBreakdown":[{"Name":"Table","Size":100,"Count":3},{"Name":"Function","Size":900,"Count":2}],
        "MemcatBreakdown":[{"Name":"default","Size":10,"Count":1},{"Name":"Cars","Size":5000,"Count":40},{"Name":"UI","Size":200,"Count":9}],
        "UserdataBreakdown":[],
        "Graph":{"Name":"root","Size":1,"TotalSize":6000,"Children":[
            {"Name":"_LOADED","Size":1,"TotalSize":2,"Children":[]},
            {"Name":"unnamed:1 =ServerScriptService.__ReniumServerRunner_1","Size":1,"TotalSize":9000,"Children":[]},
            {"Name":"unnamed:1 =ServerScriptService.RoundHandler","Size":10,"TotalSize":4000,"Children":[]}]}},
        "Refs":{"Version":1,"Roots":[{"Name":"_G","Count":1,"Instances":0,"Paths":[]}],
        "UnparentedReferences":[
            {"Name":"Model","Count":1,"Instances":2,"Paths":[["RoundHandler","cars","1"]]},
            {"Name":"Player","Count":3,"Instances":3,"Paths":[["from table field 'Ann'","from table field 'sessions'","from upvalue field 'value'","from function 'track:12 =ServerScriptService.Telemetry' field 'upvalue'","from Engine Luau reference"],["extra"]]},
            {"Name":"Event","Count":1,"Instances":1,"Paths":[["from table field 'Won'","from table field 'BattleAPI'","from table field 'shared'","from function 'unnamed:31 =ServerScriptService.__ReniumServerRunner_1' field 'env'"]]},
            {"Name":"Event","Count":1,"Instances":1,"Paths":[["from function 'unnamed:31 =ServerScriptService.__ReniumServerRunner_1' field 'env'"],["from table field 'Won'","from function 'unnamed:9 =ServerScriptService.Core' field 'upvalue'"]]},
            {"Name":"Event","Count":1,"Instances":1,"Paths":[["from table field 'Lost'","from function 'unnamed:9 =ServerScriptService.Core' field 'upvalue'"]]},
            {"Name":"Part","Count":1,"Instances":4,"Paths":[["from table field 'mine'","from function 'unnamed:31 =ServerScriptService.__ReniumServerRunner_1' field 'upvalue'"]]}]}}"#;

    #[test]
    fn save_report_keeps_the_report_and_sums_it_up() {
        let directory = std::env::temp_dir().join(format!("renium-heap-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("heap.json");
        let nested = format!("{}{{}}{}", r#"{"Children":["#.repeat(150), "]}".repeat(150));
        let report = REPORT.replace(r#""Children":[]"#, &format!(r#""Children":[{nested}]"#));
        let save = |bytes: &[u8], top| save_report(&path, bytes, Some("server"), top);
        let saved = save(report.as_bytes(), None).unwrap();
        assert_eq!(saved["target"], "server");
        let summary = &saved["summary"];
        assert_eq!(
            summary["largestScripts"][0],
            json!({"name": "ServerScriptService.RoundHandler:1", "totalSize": 4000})
        );
        assert_eq!(
            summary["unparentedInstanceReferences"],
            json!([
                {"name": "Player", "count": 3, "instances": 3, "heldBy": "Ann > sessions > ServerScriptService.Telemetry:12 track"},
                {"name": "Model", "count": 1, "instances": 2, "heldBy": "RoundHandler > cars > 1"},
                {"name": "Event", "count": 2, "instances": 2, "heldBy": "Won > ServerScriptService.Core:9"},
                {"name": "Event", "count": 1, "instances": 1, "heldBy": "Won > BattleAPI > shared"},
            ])
        );
        assert_eq!(
            summary["leftOut"],
            "chunks rbx ran: 9000 bytes, 4 instances held"
        );
        let one = save(report.as_bytes(), Some(1)).unwrap();
        assert_eq!(
            one["summary"]["memoryCategories"].as_array().unwrap().len(),
            1
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), report);
        let held = holdings(&path).unwrap();
        assert_eq!(held.objects["Function"], 2.0);
        assert_eq!(
            held.scripts,
            Amounts::from([
                ("ServerScriptService.RoundHandler:1".into(), 4000.0),
                ("_LOADED".into(), 2.0)
            ])
        );
        assert_eq!(
            held.unparented["Event held by Won > ServerScriptService.Core:9"],
            2.0
        );
        assert!(save(b"not json", None).is_err());
        let _ = std::fs::remove_dir_all(directory);
    }
}
