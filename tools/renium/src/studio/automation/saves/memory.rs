use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::copy::{Query, given, now};
use super::http::Answer;

pub(super) type Place = [String; 4];

#[derive(Default)]
pub(super) struct MemoryStores {
    maps: HashMap<Place, BTreeMap<String, Item>>,
    queues: HashMap<Place, Vec<Queued>>,
    last_id: u64,
}

struct Item {
    data: Value,
    sort_key: Value,
    usn: String,
    expires: u64,
}

struct Queued {
    data: Value,
    priority: f64,
    expires: u64,
    hidden_until: u64,
    read: String,
}

impl MemoryStores {
    pub(super) fn len(&self) -> usize {
        self.maps.values().map(BTreeMap::len).sum::<usize>()
            + self.queues.values().map(Vec::len).sum::<usize>()
    }

    pub(super) fn answer(
        &mut self,
        place: Place,
        method: &str,
        action: &[&str],
        query: &Query,
        body: &[u8],
    ) -> Result<Option<Answer>> {
        let body = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(body)?
        };
        self.last_id += 1;
        let id = format!("renium-{}", self.last_id);
        match place[1].as_str() {
            "hash-map" | "sorted-map" => {
                let map = self.maps.entry(place).or_default();
                answer_map(map, id, (method, action), query, &body)
            }
            "queue" => {
                let queue = self.queues.entry(place).or_default();
                answer_queue(queue, id, (method, action), query, &body)
            }
            _ => Ok(None),
        }
    }
}

fn answer_map(
    map: &mut BTreeMap<String, Item>,
    id: String,
    call: (&str, &[&str]),
    query: &Query,
    body: &Value,
) -> Result<Option<Answer>> {
    let now = now();
    map.retain(|_, item| item.expires > now);
    // Studio drops a whole range when one row has no `sortKey`.
    let row = |(key, item): (&String, &Item)| json!({"key": key, "data": item.data, "sortKey": item.sort_key});
    Ok(Some(match call {
        ("GET", ["item"]) => map
            .get(given(query, "key")?)
            .map_or_else(Answer::empty, |item| item.answer(200)),
        ("POST", ["item"]) => {
            let key = given(query, "key")?;
            let status = match (map.get(key), body["expect"].as_str()) {
                (Some(item), Some(expected)) if item.usn != expected => {
                    return Ok(Some(item.answer(409)));
                }
                (Some(_), _) => 200,
                (None, _) => 201,
            };
            let item = Item {
                data: body["data"].clone(),
                sort_key: body["sortKey"].clone(),
                usn: id,
                expires: expiry(now, body)?,
            };
            let answer = item.answer(status);
            map.insert(key.to_string(), item);
            answer
        }
        ("DELETE", ["item"]) => {
            map.remove(given(query, "key")?);
            Answer::empty()
        }
        ("GET", ["keys"]) => {
            let count = given(query, "count")?.parse::<usize>()?;
            let after = query.get("cursor").map_or("", String::as_str);
            let mut keys = map
                .keys()
                .filter(|key| after.is_empty() || key.as_str() > after)
                .collect::<Vec<_>>();
            let more = keys.len() > count;
            keys.truncate(count);
            let cursor = keys.last().filter(|_| more).map_or("", |key| key.as_str());
            Answer::json(200, &json!({"cursor": cursor, "keys": keys}))
        }
        ("POST", ["values"]) => {
            let items = body["keys"]
                .as_array()
                .context("the keys are missing")?
                .iter()
                .filter_map(|key| map.get_key_value(key.as_str()?))
                .map(row)
                .collect::<Vec<_>>();
            Answer::json(200, &json!({"items": items}))
        }
        ("POST", ["item", "range"]) => {
            let mut rows = map
                .iter()
                .filter(|(key, item)| {
                    item.is_past(key, &body["lowerBound"], Ordering::Greater)
                        && item.is_past(key, &body["upperBound"], Ordering::Less)
                })
                .collect::<Vec<_>>();
            rows.sort_by(|a, b| {
                compare_sort_keys(&a.1.sort_key, &b.1.sort_key).then_with(|| a.0.cmp(b.0))
            });
            if body["ascending"] == false {
                rows.reverse();
            }
            let count = body["count"].as_u64().context("the count is missing")?;
            rows.truncate(usize::try_from(count)?);
            let items = rows.into_iter().map(row).collect::<Vec<_>>();
            Answer::json(200, &json!({"items": items}))
        }
        ("GET", ["size"]) => Answer::json(200, &json!({"size": map.len()})),
        _ => return Ok(None),
    }))
}

fn answer_queue(
    queue: &mut Vec<Queued>,
    id: String,
    call: (&str, &[&str]),
    query: &Query,
    body: &Value,
) -> Result<Option<Answer>> {
    let now = now();
    queue.retain(|item| item.expires > now);
    let is_true = |name: &str| {
        query
            .get(name)
            .is_some_and(|value| value.eq_ignore_ascii_case("true"))
    };
    Ok(Some(match call {
        ("POST", ["add"]) => {
            let priority = body["priority"].as_f64().unwrap_or_default();
            let place = queue.partition_point(|item| item.priority >= priority);
            queue.insert(
                place,
                Queued {
                    data: body["data"].clone(),
                    priority,
                    expires: expiry(now, body)?,
                    hidden_until: 0,
                    read: String::new(),
                },
            );
            Answer::empty()
        }
        ("POST", ["read"]) => {
            let count = given(query, "count")?.parse::<usize>()?;
            let hidden = given(query, "invisibilityTimeout")?.parse::<u64>()?;
            let mut items = queue
                .iter_mut()
                .filter(|item| item.hidden_until <= now)
                .take(count)
                .collect::<Vec<_>>();
            if items.is_empty() || is_true("allOrNothing") && items.len() < count {
                return Ok(Some(Answer::empty()));
            }
            for item in &mut items {
                item.hidden_until = now.saturating_add(hidden);
                item.read.clone_from(&id);
            }
            let data = items.iter().map(|item| &item.data).collect::<Vec<_>>();
            Answer::json(200, &json!({"data": data, "id": id}))
        }
        ("POST", ["remove"]) => {
            let read = given(query, "id")?;
            queue.retain(|item| item.read != read);
            Answer::empty()
        }
        ("GET", ["size"]) => {
            let visible_only = is_true("excludeInvisible");
            let size = queue
                .iter()
                .filter(|item| !visible_only || item.hidden_until <= now)
                .count();
            Answer::json(200, &json!({"size": size}))
        }
        _ => return Ok(None),
    }))
}

impl Item {
    fn answer(&self, status: u16) -> Answer {
        let mut value = json!({"usn": self.usn, "data": self.data});
        if !self.sort_key.is_null() {
            value["sortKey"] = self.sort_key.clone();
        }
        Answer::json(status, &value)
    }

    /// Studio sends a bound that was not given as a table without keys.
    fn is_past(&self, key: &str, bound: &Value, side: Ordering) -> bool {
        let (sort_key, other) = (&bound["sortKey"], bound["key"].as_str());
        let order = compare_sort_keys(&self.sort_key, sort_key);
        sort_key.is_null() && other.is_none()
            || other.map_or(order, |other| order.then_with(|| key.cmp(other))) == side
    }
}

fn compare_sort_keys(a: &Value, b: &Value) -> Ordering {
    let kind = |value: &Value| match value {
        Value::Number(_) => 0,
        Value::String(_) => 1,
        _ => 2,
    };
    let number = |value: &Value| value.as_f64().unwrap_or_default();
    kind(a)
        .cmp(&kind(b))
        .then_with(|| number(a).total_cmp(&number(b)))
        .then_with(|| a.as_str().cmp(&b.as_str()))
}

fn expiry(now: u64, body: &Value) -> Result<u64> {
    let life = body["expires"].as_u64().context("the expiry is missing")?;
    Ok(now.saturating_add(life))
}
