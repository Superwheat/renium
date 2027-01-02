use anyhow::{Result, bail};
use serde_json::{Map, Value};

/// Three versions of a JSON file merged: an entry only one side changed is as
/// that side has it. Lists of objects are merged by their entries. `prefer`
/// (`true` ours) decides what both sides changed.
pub(super) fn merged(
    base: Option<&Value>,
    ours: Option<&Value>,
    theirs: Option<&Value>,
    prefer: Option<bool>,
) -> Result<Value> {
    let merged = merge(&mut Vec::new(), [base, ours, theirs], prefer)?;
    Ok(merged.unwrap_or_default())
}

fn merge(
    at: &mut Vec<String>,
    [base, ours, theirs]: [Option<&Value>; 3],
    prefer: Option<bool>,
) -> Result<Option<Value>> {
    if ours == theirs || theirs == base {
        return Ok(ours.cloned());
    }
    if ours == base {
        return Ok(theirs.cloned());
    }
    let is_list = |value: Option<&Value>| {
        let entries = value.and_then(Value::as_array);
        entries.is_some_and(|entries| {
            entries.iter().all(Value::is_object) || at.last().is_some_and(|key| key == "placeOrder")
        })
    };
    if let (Some(Value::Object(ours)), Some(Value::Object(theirs))) = (ours, theirs) {
        let none = Map::new();
        let base = base.and_then(Value::as_object).unwrap_or(&none);
        let sides = [base, ours, theirs].map(|side| {
            let entries = side.iter();
            entries.map(|(key, value)| (key.clone(), value)).collect()
        });
        let entries = merge_entries(at, &sides, prefer)?;
        return Ok(Some(Value::Object(entries.into_iter().collect())));
    }
    if is_list(ours) && is_list(theirs) {
        let sides = [base, ours, theirs].map(|side| {
            let entries = side.and_then(Value::as_array).into_iter().flatten();
            let id = |entry: &Value| entry["id"].as_str().map(str::to_string);
            entries
                .map(|entry| (id(entry).unwrap_or_else(|| entry.to_string()), entry))
                .collect()
        });
        let entries = merge_entries(at, &sides, prefer)?;
        let entries = entries.into_iter().map(|(_, entry)| entry);
        return Ok(Some(Value::Array(entries.collect())));
    }
    match prefer {
        Some(true) => Ok(ours.cloned()),
        Some(false) => Ok(theirs.cloned()),
        None => bail!("both sides changed {}", at.join(".")),
    }
}

/// The entries of ours in their order, then those only theirs has.
fn merge_entries(
    at: &mut Vec<String>,
    [base, ours, theirs]: &[Vec<(String, &Value)>; 3],
    prefer: Option<bool>,
) -> Result<Vec<(String, Value)>> {
    fn find<'a>(side: &[(String, &'a Value)], key: &str) -> Option<&'a Value> {
        let mut entries = side.iter();
        entries
            .find(|(name, _)| name == key)
            .map(|(_, value)| *value)
    }
    let added = theirs.iter().filter(|(key, _)| find(ours, key).is_none());
    let mut entries = Vec::new();
    for (key, _) in ours.iter().chain(added) {
        at.push(key.clone());
        let sides = [base, ours, theirs].map(|side| find(side, key));
        entries.extend(merge(at, sides, prefer)?.map(|value| (key.clone(), value)));
        at.pop();
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::merged;
    use serde_json::json;

    #[test]
    fn links_of_two_branches_come_together_and_one_changed_twice_does_not() {
        let link = |id: &str, source: &str| json!({"id": id, "source": source, "targets": []});
        let base = json!({"links": [link("a", "1"), link("b", "1")], "broken": []});
        let ours = json!({"links": [link("a", "2"), link("b", "1"), link("c", "1")], "broken": []});
        let theirs = json!({"links": [link("a", "1"), link("d", "1")], "broken": []});
        let merge = |ours, theirs, prefer| merged(Some(&base), Some(ours), Some(theirs), prefer);
        let both = json!({"links": [link("a", "2"), link("c", "1"), link("d", "1")], "broken": []});
        assert_eq!(merge(&ours, &theirs, None).unwrap(), both);
        let other = json!({"links": [link("a", "3"), link("b", "1")], "broken": []});
        let error = merge(&ours, &other, None).unwrap_err().to_string();
        assert_eq!(error, "both sides changed links.a.source");
        let theirs = merge(&ours, &other, Some(false)).unwrap();
        assert_eq!(theirs["links"][0], link("a", "3"));
        assert_eq!(theirs["links"][2], link("c", "1"));
        let same = json!({"links": [link("a", "4"), link("b", "1")], "broken": []});
        assert_eq!(merge(&same, &same, None).unwrap(), same);
        let paths = [json!({"path": ["A", "B"]}), json!({"path": ["A", "C"]})];
        assert!(merged(None, Some(&paths[0]), Some(&paths[1]), None).is_err());
        let none = json!({"path": []});
        let emptied = merged(Some(&paths[0]), Some(&paths[1]), Some(&none), None);
        let error = emptied.unwrap_err().to_string();
        assert_eq!(error, "both sides changed path");
    }
}
