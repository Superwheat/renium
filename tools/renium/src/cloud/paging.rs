//! Following page tokens for list operations and merging the pages into one
//! result.
use std::collections::HashSet;
use std::num::NonZeroUsize;

use anyhow::Result;
use serde_json::{Value, json};

pub(super) const PAGE_SIZE: u32 = 100;
const MAX_PAGES: usize = 1000;
const TOKEN_FIELDS: &[&str] = &["nextPageToken", "nextPageCursor", "nextCursor"];

/// How much to fetch: `limit` items in total, over at most `pages` requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Plan {
    limit: Option<usize>,
    pages: usize,
}

impl Plan {
    pub(super) fn new(limit: Option<u32>, pages: Option<NonZeroUsize>, all: bool) -> Self {
        let pages = match pages {
            Some(pages) => pages.get(),
            None if all || limit.is_some() => MAX_PAGES,
            None => 1,
        };
        Self {
            limit: limit.map(|limit| limit as usize),
            pages,
        }
    }
}

/// The query names one paged operation uses for its page size and token, and
/// the most items it puts on a page.
pub(super) struct Pager<'a> {
    pub(super) size: Option<&'a str>,
    pub(super) token: &'a str,
    pub(super) page: u32,
    pub(super) plan: Plan,
}

pub(super) struct Pages {
    pub(super) body: Value,
    pub(super) more: bool,
}

impl Pager<'_> {
    /// Whether the token is the number of items to skip, which the API does
    /// not name.
    fn skips(&self) -> bool {
        self.token.eq_ignore_ascii_case("skip")
    }

    fn page_size(&self, collected: usize) -> Option<usize> {
        let page = self.page as usize;
        match self.plan.limit {
            // The older APIs take 10, 25, 50 or 100 here.
            _ if self.size == Some("limit") => Some(page),
            Some(limit) => Some(limit.saturating_sub(collected).min(page)),
            None => (self.plan.pages > 1 || self.skips()).then_some(page),
        }
    }

    fn next(&self, body: &Value, reached: usize, full: bool) -> Option<String> {
        if self.skips() {
            let total = body["total"].as_u64();
            let more = full && total.is_none_or(|total| total > reached as u64);
            return more.then(|| reached.to_string());
        }
        next_token(body)
    }

    /// Fetches pages until the plan is met, a page or its cursor repeats, or
    /// the API has no next page.
    pub(super) fn collect(
        &self,
        mut request: Value,
        mut fetch: impl FnMut(&Value) -> Result<Value>,
    ) -> Result<Pages> {
        let mut merged = Value::Null;
        let mut items = 0;
        let mut pages = 0;
        let mut seen = HashSet::new();
        let query = &request["query"];
        let start = query[self.token].as_str().map(str::to_owned);
        let skipped = start.as_deref().and_then(|start| start.parse().ok());
        let skipped: usize = skipped.unwrap_or(0);
        seen.extend(start);
        let size = self
            .size
            .filter(|size| self.plan.limit.is_some() || query[*size].is_null());
        loop {
            if let Some((name, size)) = size.zip(self.page_size(items)) {
                request["query"][name] = json!(size);
            }
            let asked = self.size.and_then(|size| request["query"][size].as_u64());
            let body = fetch(&request)?;
            pages += 1;
            let added = item_count(&body);
            let full = asked.is_none_or(|asked| added as u64 >= asked);
            let mut token = self
                .next(&body, skipped + items + added, full)
                .filter(|cursor| seen.insert(cursor.clone()));
            if repeats(&merged, &body) {
                token = None;
            } else {
                items += added;
                append(&mut merged, body);
            }
            // A last page may name a next one that is empty or repeats it;
            // two looks ahead tell.
            let last = pages >= self.plan.pages && (full || pages > 2);
            let met = self.plan.limit.is_some_and(|limit| items >= limit);
            match token {
                Some(token) if !last && !met => {
                    request["query"][self.token] = Value::String(token);
                }
                token => return Ok(finish(merged, token, self.plan.limit)),
            }
        }
    }
}

fn next_token(body: &Value) -> Option<String> {
    if body.get("hasMore").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    TOKEN_FIELDS
        .iter()
        .find_map(|field| body.get(*field)?.as_str())
        .filter(|token| !token.is_empty())
        .map(str::to_string)
}

fn lists(body: &Value) -> impl Iterator<Item = (&String, &Vec<Value>)> {
    let fields = body.as_object().into_iter().flatten();
    fields.filter_map(|(name, value)| Some((name, value.as_array()?)))
}

fn item_count(body: &Value) -> usize {
    lists(body).map(|(_, items)| items.len()).sum()
}

/// Whether a page holds what the pages before it ended with.
fn repeats(merged: &Value, page: &Value) -> bool {
    item_count(page) > 0
        && lists(page).all(|(name, items)| {
            let before = merged[name].as_array();
            before.is_some_and(|before| before.ends_with(items))
        })
}

fn append(merged: &mut Value, page: Value) {
    let Some(before) = merged.as_object_mut() else {
        *merged = page;
        return;
    };
    let Value::Object(page) = page else {
        return;
    };
    for (name, value) in page {
        if let Value::Array(more) = value
            && let Value::Array(items) = before.entry(name).or_insert_with(|| json!([]))
        {
            items.extend(more);
        }
    }
}

fn finish(mut body: Value, token: Option<String>, limit: Option<usize>) -> Pages {
    let mut more = token.is_some();
    if let Some(object) = body.as_object_mut() {
        let mut token = token.map_or(Value::Null, Value::String);
        for items in object.values_mut().filter_map(Value::as_array_mut) {
            if let Some(limit) = limit.filter(|limit| items.len() > *limit) {
                // The token leads past the items that are cut here.
                items.truncate(limit);
                more = true;
                token = Value::Null;
            }
        }
        let known = |field: &&&str| object.contains_key(**field);
        let field = TOKEN_FIELDS.iter().find(known).copied();
        if field.is_some() || more {
            object.insert(field.unwrap_or("nextCursor").to_string(), token);
        }
        if object.contains_key("hasMore") {
            object.insert("hasMore".to_string(), Value::Bool(more));
        }
        if more {
            object.insert("more".to_string(), Value::Bool(true));
        }
    }
    Pages { body, more }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pages of a source whose tokens are `t` and the index of the page
    /// they lead to, or a number of items to skip.
    fn run(size: &str, token: &str, plan: Plan, source: &[Value]) -> (Pages, Vec<Value>) {
        let pager = Pager {
            size: Some(size),
            token,
            page: PAGE_SIZE,
            plan,
        };
        let mut requests = Vec::new();
        let result = pager.collect(json!({ "query": {} }), |request| {
            let index = requests.len();
            let query = &request["query"];
            if let Some(token) = query[token].as_str().and_then(|t| t.strip_prefix('t')) {
                assert_eq!(token.parse::<usize>().unwrap(), index);
            }
            requests.push(query.clone());
            Ok(source[index].clone())
        });
        (result.unwrap(), requests)
    }

    #[test]
    fn a_list_ends_where_its_pages_do_and_says_when_it_is_cut() {
        let all = Plan::new(None, None, true);
        let page = Plan::new(None, None, false);
        let first = |limit| Plan::new(Some(limit), None, false);
        let items = |from: usize, to: usize| (from..to).collect::<Vec<_>>();
        for (name, size, token, plan, source, listed, more, next) in [
            (
                "sparse pages go on until the cursor repeats",
                "pageSize",
                "pageToken",
                all,
                vec![
                    json!({"nextPageToken": "t1"}),
                    json!({"items": [1], "nextPageToken": "t2"}),
                    json!({"items": [], "nextPageToken": "t3"}),
                    json!({"items": [2], "nextPageToken": "t1"}),
                ],
                vec![1, 2],
                false,
                json!(null),
            ),
            (
                "one page and what is left",
                "pageSize",
                "pageToken",
                page,
                vec![json!({"items": [1, 2], "nextPageToken": "t1"})],
                vec![1, 2],
                true,
                json!("t1"),
            ),
            (
                "a last page that leads to nothing and back to itself",
                "limit",
                "cursor",
                page,
                vec![
                    json!({"items": [1], "nextPageCursor": "t1"}),
                    json!({"nextPageCursor": "t2"}),
                    json!({"items": [1], "nextPageCursor": "t1"}),
                ],
                vec![1],
                false,
                json!(null),
            ),
            (
                "a page of fixed size cut to the limit",
                "limit",
                "cursor",
                first(3),
                vec![json!({"items": items(0, 100), "nextPageCursor": "t1"})],
                items(0, 3),
                true,
                json!(null),
            ),
            (
                "offsets",
                "maxPageSize",
                "skip",
                all,
                vec![
                    json!({"items": items(0, 100)}),
                    json!({"items": items(100, 130)}),
                ],
                items(0, 130),
                false,
                json!(null),
            ),
            (
                "an offset short of the total",
                "maxPageSize",
                "skip",
                first(2),
                vec![json!({"items": [0, 1], "total": 3})],
                vec![0, 1],
                true,
                json!("2"),
            ),
        ] {
            let (result, requests) = run(size, token, plan, &source);
            assert_eq!(requests.len(), source.len(), "{name}");
            assert_eq!(result.body["items"], json!(listed), "{name}");
            assert_eq!(result.more, more, "{name}");
            let given = TOKEN_FIELDS
                .iter()
                .find_map(|field| result.body.get(*field));
            assert_eq!(given.unwrap_or(&Value::Null), &next, "{name}");
        }
    }
}
