use super::*;
use anyhow::ensure;
use serde::{Deserialize, Serialize};

const TOP_ENTRIES: usize = 10;
const TOP_REFERENCES: usize = 15;
const PATHS_PER_REFERENCE: usize = 3;

/// Writes the Luau heap report a play runtime returned and summarises it:
/// the largest memory categories, tags and scripts, and the Instances that
/// left the DataModel but are still referenced from Luau, with the paths
/// that keep them alive.
pub(super) fn save_report(path: &Path, result: &Value) -> Result<Value> {
    let encoded = result["data"]
        .as_str()
        .context("Heap response omitted the report")?;
    let bytes = base64::decode(encoded).context("Invalid Luau heap report encoding")?;
    ensure!(
        result["bytes"].as_u64() == Some(bytes.len() as u64) && !bytes.is_empty(),
        "Luau heap report was incomplete; no file was written"
    );
    let report: Snapshot =
        serde_json::from_slice(&bytes).context("Invalid Luau heap report from Studio")?;
    let path = std::path::absolute(path)?;
    crate::system::files::atomic_write_file(&path, &bytes)?;
    Ok(json!({
        "ok": true,
        "path": path,
        "bytes": bytes.len(),
        "target": result["target"],
        "runtimeId": result["runtimeId"],
        "pid": result["pid"],
        "summary": summarize(report),
        "hint": "unparentedInstanceReferences are Instances outside the DataModel that Luau still holds, with the paths keeping them alive; the file has the full per-script graph under Report.Graph and every root under Refs.Roots",
    }))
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
    version: Value,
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

#[derive(Deserialize, Serialize)]
#[serde(rename_all(deserialize = "PascalCase", serialize = "camelCase"))]
struct Script {
    name: String,
    total_size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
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

fn summarize(snapshot: Snapshot) -> Value {
    let Snapshot { report, refs } = snapshot;
    let mut scripts = report.graph.children;
    scripts.sort_by_key(|s| std::cmp::Reverse(s.total_size));
    scripts.truncate(TOP_ENTRIES);
    let root_count = refs.roots.len();
    // Version 2 can list unparented Instances in Roots instead.
    let mut entries =
        if refs.unparented_references.is_empty() && refs.version.is_none_or(|v| v >= 2) {
            refs.roots
        } else {
            refs.unparented_references
        };
    entries.sort_by_key(|r| std::cmp::Reverse(r.instances));
    let references: Vec<_> = entries
        .into_iter()
        .take(TOP_REFERENCES)
        .map(|r| {
            let paths: Vec<_> = r
                .paths
                .iter()
                .take(PATHS_PER_REFERENCE)
                .map(|p| p.join(" > "))
                .collect();
            json!({"name": r.name, "count": r.count, "instances": r.instances, "paths": paths})
        })
        .collect();
    json!({
        "version": report.version,
        "memoryCategories": top_stats(&report.memcat_breakdown),
        "objectTags": top_stats(&report.tag_breakdown),
        "userdata": top_stats(&report.userdata_breakdown),
        "graphTotalSize": report.graph.total_size,
        "largestScripts": scripts,
        "rootReferences": root_count,
        "unparentedInstanceReferences": references,
    })
}

fn top_stats(entries: &Value) -> Vec<Value> {
    let mut entries: Vec<_> = entries.as_array().into_iter().flatten().collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry["Size"].as_u64().unwrap_or(0)));
    entries
        .into_iter()
        .take(TOP_ENTRIES)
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
            {"Name":"Small","Source":"ServerScriptService.Small","Size":1,"TotalSize":2,"Children":[]},
            {"Name":"RoundHandler","Source":"ServerScriptService.RoundHandler","Size":10,"TotalSize":4000,"Children":[]}]}},
        "Refs":{"Version":1,"Roots":[{"Name":"_G","Count":1,"Instances":0,"Paths":[]}],
        "UnparentedReferences":[
            {"Name":"Model","Count":1,"Instances":2,"Paths":[["RoundHandler","cars","1"]]},
            {"Name":"Player","Count":3,"Instances":3,"Paths":[["Telemetry","sessions","Player2"],["Telemetry","sessions","Player3"],["AC","tracked","Player2"],["extra"]]}]}}"#;

    #[test]
    fn save_report_writes_the_decoded_json_and_refuses_short_data() {
        let directory = std::env::temp_dir().join(format!("renium-heap-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("heap.json");
        let nested = format!("{}{{}}{}", r#"{"Children":["#.repeat(150), "]}".repeat(150));
        let report = REPORT.replace(r#""Children":[]"#, &format!(r#""Children":[{nested}]"#));
        let result = json!({
            "data": base64::encode(report.as_bytes()),
            "bytes": report.len(),
            "target": "server",
            "runtimeId": "r1",
            "pid": 7,
        });
        let saved = save_report(&path, &result).unwrap();
        assert_eq!(saved["target"], "server");
        assert_eq!(saved["bytes"], report.len());
        assert_eq!(
            saved["summary"]["largestScripts"][0]["name"],
            "RoundHandler"
        );
        assert_eq!(
            saved["summary"]["unparentedInstanceReferences"][0]["name"],
            "Player"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), report);
        let mut short = result.clone();
        short["bytes"] = json!(report.len() - 1);
        assert!(save_report(&path, &short).is_err());
        let mut text = result;
        text["data"] = json!(base64::encode(b"not json"));
        text["bytes"] = json!(8);
        assert!(save_report(&path, &text).is_err());
        let _ = std::fs::remove_dir_all(directory);
    }
}
