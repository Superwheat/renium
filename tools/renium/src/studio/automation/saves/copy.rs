use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use md5::{Digest, Md5};
use regex::Regex;
use serde_json::{Value, json};

use super::READ_WAIT;
use super::http::{Answer, Request};
use super::memory::MemoryStores;
use crate::app::timing::current_millis;
use crate::cli::Seed;
use crate::system::LockRecover;

/// The longest wait of a save for the real value that it replaces.
const REPLACED_WAIT: Duration = Duration::from_secs(1);

pub(super) trait Real {
    fn object(&self, key: &ObjectKey, wait: Duration) -> Result<Object>;
    fn number(&self, key: &NumberKey) -> Result<Value>;
    fn get(&self, url: &str) -> Result<Value>;
}

pub(super) enum Reply {
    Answer(Answer),
    Real,
    Refused,
}

pub(super) type Query = HashMap<String, String>;

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(super) struct ObjectKey {
    pub(super) universe: String,
    pub(super) store: String,
    pub(super) key: String,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Object {
    pub(super) created: u64,
    pub(super) versions: Vec<Version>,
    pub(super) removed: HashSet<String>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Version {
    pub(super) id: String,
    pub(super) time: u64,
    pub(super) body: Option<Vec<u8>>,
    pub(super) users: String,
    pub(super) attributes: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(super) struct NumberKey {
    pub(super) universe: String,
    pub(super) scope: String,
    pub(super) store: String,
    pub(super) key: String,
}

#[derive(Default)]
struct Number {
    value: Option<Value>,
    usn: Option<String>,
}

#[derive(Default)]
struct State {
    objects: HashMap<ObjectKey, Object>,
    numbers: HashMap<NumberKey, Number>,
    memory: MemoryStores,
    /// The awards held back, as `user/badge`.
    badges: BTreeSet<String>,
    listings: HashMap<String, Listing>,
    used: BTreeSet<UsedKey>,
    /// The keys asked for since the test started.
    asked: BTreeSet<String>,
    last_id: u64,
}

/// Store, scope and key, and whether the store is an ordered one.
type UsedKey = (String, String, String, bool);
const USED_KEYS: usize = 1000;

#[derive(Default)]
pub(super) struct Stores {
    state: Mutex<State>,
    user: Mutex<Option<String>>,
}

impl State {
    fn use_key(&mut self, store: &str, scope: &str, key: &str, ordered: bool) {
        if !store.starts_with("renium") && self.asked.len() < USED_KEYS {
            self.asked.insert(key.into());
        }
        if self.used.len() < USED_KEYS && !store.starts_with("renium") {
            self.used
                .insert((store.into(), scope.into(), key.into(), ordered));
        }
    }

    fn next_id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    fn next_version(&mut self, body: Option<Vec<u8>>, request: &Request) -> Version {
        let time = now();
        let header = |name| request.header(name).unwrap_or_default().to_string();
        let deleted = body.is_none();
        Version {
            id: format!("{time:016X}.{:010X}.{time:016X}.01", self.next_id()),
            time,
            body,
            users: if deleted {
                String::new()
            } else {
                header("roblox-object-userids")
            },
            attributes: if deleted {
                String::new()
            } else {
                header("roblox-object-attributes")
            },
        }
    }
}

impl Object {
    fn current(&self) -> Option<&Version> {
        self.versions
            .last()
            .filter(|version| version.body.is_some())
    }

    fn push(&mut self, version: Version) {
        if self.current().is_none() {
            self.created = version.time;
        }
        self.versions.push(version);
    }

    fn answer(&self, status: u16, version: &Version) -> Answer {
        let body = version.body.clone().unwrap_or_default();
        let mut headers = vec![
            ("Content-Type", "application/json".to_string()),
            ("ETag", format!("\"{}\"", version.id)),
            ("Roblox-Object-Version-Id", version.id.clone()),
            ("Roblox-Object-Created-Time", stamp(self.created)),
            ("Roblox-Object-Version-Created-Time", stamp(version.time)),
            ("Content-MD5", base64::encode(Md5::digest(&body))),
        ];
        for (name, value) in [
            ("Roblox-Object-Userids", &version.users),
            ("Roblox-Object-Attributes", &version.attributes),
        ] {
            if !value.is_empty() {
                headers.push((name, value.clone()));
            }
        }
        Answer {
            status,
            headers,
            body,
        }
    }
}

impl Stores {
    /// Begins a test. The first of several test players gets the saves of
    /// `user`, so what one test saves is there when the user plays alone, and
    /// the other way.
    pub(super) fn play_as(&self, user: Option<String>) {
        *self.user.lock_recover() = user;
        self.state.lock_recover().asked.clear();
    }

    /// The `players`, by user id, of whom the test asked for no key yet; none
    /// when the game asked for no key at all.
    pub(super) fn unread<'a>(&self, players: &'a [String]) -> Vec<&'a str> {
        let state = self.state.lock_recover();
        let holds = |key: &str, id: &str| {
            key.match_indices(id).any(|(at, _)| {
                let digit = |byte: Option<&u8>| byte.is_some_and(u8::is_ascii_digit);
                let bytes = key.as_bytes();
                !digit(at.checked_sub(1).and_then(|at| bytes.get(at)))
                    && !digit(bytes.get(at + id.len()))
            })
        };
        let unread = |id: &&str| !state.asked.iter().any(|key| holds(key, id));
        let players = players.iter().map(String::as_str);
        players
            .filter(|_| !state.asked.is_empty())
            .filter(unread)
            .collect()
    }

    /// Puts a save in place of the one a key has; null leaves the key empty.
    pub(super) fn seed(&self, universe: &str, seed: &Seed) {
        let mut state = self.state.lock_recover();
        let mut object = Object::default();
        if !seed.value.is_null() {
            let body = seed.value.to_string().into_bytes();
            object.push(state.next_version(Some(body), &Request::default()));
        }
        let key = ObjectKey {
            universe: universe.to_string(),
            store: seed.store.clone(),
            key: format!("global/{}", seed.key),
        };
        state.objects.insert(key, object);
        let global = "global".to_string();
        let used = (seed.store.clone(), global, seed.key.clone(), false);
        state.used.insert(used);
    }

    fn key_of_user(&self, key: &str) -> String {
        static FIRST: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(^|[^A-Za-z0-9])-1($|[^0-9])").unwrap());
        let user = self.user.lock_recover();
        user.as_ref().map_or_else(
            || key.to_string(),
            |user| {
                FIRST
                    .replace(key, format!("${{1}}{user}${{2}}"))
                    .into_owned()
            },
        )
    }

    /// The address of the real value a request asks for.
    pub(super) fn real_target(&self, target: &str) -> String {
        let Ok(mut url) = url::Url::parse(&format!("https://{target}")) else {
            return target.to_string();
        };
        let asked = url.query_pairs().into_owned().collect::<Vec<_>>();
        let pairs = asked.iter().map(|(name, value)| {
            let keyed = matches!(name.as_str(), "objectKey" | "target");
            let value = if keyed {
                self.key_of_user(value)
            } else {
                value.clone()
            };
            (name.clone(), value)
        });
        let pairs = pairs.collect::<Vec<_>>();
        if pairs == asked {
            return target.to_string();
        }
        url.query_pairs_mut().clear().extend_pairs(pairs);
        url[url::Position::BeforeHost..].to_string()
    }

    pub(super) fn used(&self) -> Vec<UsedKey> {
        self.state.lock_recover().used.iter().cloned().collect()
    }

    pub(super) fn changed(&self) -> usize {
        let state = self.state.lock_recover();
        state.objects.len() + state.numbers.len() + state.memory.len()
    }

    pub(super) fn badges(&self) -> BTreeSet<String> {
        self.state.lock_recover().badges.clone()
    }

    pub(super) fn answer(&self, request: &Request, real: Option<&dyn Real>) -> Result<Reply> {
        let url = url::Url::parse(&format!("https://{}", request.target))?;
        let path = url.path().trim_matches('/');
        let path = path.strip_prefix("api-key/").unwrap_or(path);
        let parts = path.split('/').collect::<Vec<_>>();
        let query = url.query_pairs().into_owned().collect::<Query>();
        let method = request.method.as_str();
        match (method, parts.as_slice()) {
            ("GET", ["v2", "persistence", universe, "datastores"]) => {
                self.stores(request, universe, &query, real)
            }
            ("GET", ["v2", "persistence", universe, "datastores", "objects"]) => {
                self.keys(request, universe, &query, real)
            }
            (
                _,
                [
                    "v2",
                    "persistence",
                    universe,
                    "datastores",
                    "objects",
                    "object",
                    action @ ..,
                ],
            ) => {
                let asked = given(&query, "objectKey")?;
                let key = ObjectKey {
                    universe: universe.to_string(),
                    store: given(&query, "datastore")?.to_string(),
                    key: self.key_of_user(asked),
                };
                if let Some((scope, name)) = asked.split_once('/') {
                    self.state
                        .lock_recover()
                        .use_key(&key.store, scope, name, false);
                }
                match (method, action) {
                    ("GET", []) => Ok(self.object(&key, &query, real)),
                    ("GET", ["versions"]) => self.versions(request, &key, &query, real),
                    ("POST", []) => self.set(&key, request, real),
                    ("POST", ["increment"]) => self.increment(&key, &query, request, real),
                    ("DELETE", []) => self.remove(&key, &query, request, real),
                    _ => Ok(Reply::Refused),
                }
            }
            (_, ["v1", "persistence", "sorted", action @ ..]) => {
                let universe = request.header("roblox-universe-id").unwrap_or_default();
                self.sorted(request, universe, action, &query, real)
            }
            (_, ["ums-service", "studio", kind, "v1", action @ ..]) => {
                let place = [
                    query.get("universeId").map_or("", String::as_str),
                    kind,
                    given(&query, "name")?,
                    request.header("rbx-memorystore-scope").unwrap_or_default(),
                ]
                .map(str::to_string);
                let answer = self.state.lock_recover().memory.answer(
                    place,
                    method,
                    action,
                    &query,
                    &request.body,
                )?;
                Ok(answer.map_or(Reply::Refused, Reply::Answer))
            }
            ("POST", ["v1", "users", user, "badges", badge, "award-badge"]) => {
                let badges = &mut self.state.lock_recover().badges;
                let is_new = badges.insert(format!("{user}/{badge}"));
                Ok(Reply::Answer(Answer::json(
                    if is_new { 200 } else { 409 },
                    &json!({"creatorType": "User", "creatorId": user.parse::<u64>()?}),
                )))
            }
            ("GET", ["v1", "universes", _, "configuration"]) => Ok(Reply::Answer(Answer::json(
                200,
                &json!({"isStudioAccessToApisAllowed": true}),
            ))),
            _ => Ok(Reply::Refused),
        }
    }

    fn object(&self, key: &ObjectKey, query: &Query, real: Option<&dyn Real>) -> Reply {
        let state = self.state.lock_recover();
        let untouched = || untouched(real, Answer::empty());
        let Some(object) = state.objects.get(key) else {
            return untouched();
        };
        let version = if let Some(id) = query.get("version") {
            if object.removed.contains(id) {
                return Reply::Answer(Answer::error(404, "this version was removed"));
            }
            object.versions.iter().find(|version| version.id == *id)
        } else if let Some(time) = query.get("versionCurrentTime") {
            let time = moment(time).unwrap_or(u64::MAX);
            object.versions.iter().rfind(|version| version.time <= time)
        } else if let Some(version) = object.versions.last() {
            Some(version)
        } else {
            return Reply::Answer(Answer::empty());
        };
        version.map_or_else(untouched, |version| {
            Reply::Answer(if version.body.is_some() {
                object.answer(200, version)
            } else {
                Answer::empty()
            })
        })
    }

    fn touch_object(&self, key: &ObjectKey, real: Option<&dyn Real>, wait: Duration) -> Result<()> {
        if !self.state.lock_recover().objects.contains_key(key) {
            let read = |real: &dyn Real| real.object(key, wait);
            let object = real.map_or_else(|| Ok(Object::default()), read)?;
            let mut state = self.state.lock_recover();
            state.objects.entry(key.clone()).or_insert(object);
        }
        Ok(())
    }

    fn set(&self, key: &ObjectKey, request: &Request, real: Option<&dyn Real>) -> Result<Reply> {
        serde_json::from_slice::<serde::de::IgnoredAny>(&request.body)
            .context("the value is not JSON")?;
        // Where Studio does not tell in time what the save replaces, the game
        // knows it best: it is saved all the same.
        let known = self.touch_object(key, real, REPLACED_WAIT).is_ok();
        let mut state = self.state.lock_recover();
        let version = state.next_version(Some(request.body.clone()), request);
        let object = state.objects.entry(key.clone()).or_default();
        let current = object.current();
        let expected = request
            .header("if-match")
            .map(|tag| tag.trim_start_matches("W/").trim_matches('"'));
        let conflict = known
            && (expected.is_some_and(|tag| current.is_none_or(|current| current.id != tag))
                || request.header("if-none-match").is_some() && current.is_some());
        if conflict {
            return Ok(Reply::Answer(current.map_or_else(
                || Answer {
                    status: 412,
                    ..Answer::empty()
                },
                |current| object.answer(412, current),
            )));
        }
        let (id, time) = (version.id.clone(), version.time);
        object.push(version);
        Ok(Reply::Answer(Answer::json(
            200,
            &json!({
                "version": id,
                "deleted": false,
                "contentLength": request.body.len(),
                "createdTime": stamp(time),
                "objectCreatedTime": stamp(object.created),
            }),
        )))
    }

    fn increment(
        &self,
        key: &ObjectKey,
        query: &Query,
        request: &Request,
        real: Option<&dyn Real>,
    ) -> Result<Reply> {
        self.touch_object(key, real, READ_WAIT)?;
        let mut state = self.state.lock_recover();
        let current = state.objects[key]
            .current()
            .and_then(|version| version.body.as_deref())
            .map(serde_json::from_slice::<Value>)
            .transpose()?;
        let Some(sum) = add(current.as_ref(), given(query, "incrementBy")?) else {
            return Ok(Reply::Answer(Answer::error(
                400,
                "the value is not a number",
            )));
        };
        let version = state.next_version(Some(sum.to_string().into_bytes()), request);
        let object = state.objects.entry(key.clone()).or_default();
        object.push(version.clone());
        Ok(Reply::Answer(object.answer(200, &version)))
    }

    fn remove(
        &self,
        key: &ObjectKey,
        query: &Query,
        request: &Request,
        real: Option<&dyn Real>,
    ) -> Result<Reply> {
        self.touch_object(key, real, READ_WAIT)?;
        let mut state = self.state.lock_recover();
        let removed = state.next_version(None, request);
        let object = state.objects.entry(key.clone()).or_default();
        if let Some(id) = query.get("version") {
            object.versions.retain(|version| version.id != *id);
            object.removed.insert(id.clone());
            return Ok(Reply::Answer(Answer::empty()));
        }
        let answer = object.current().map(|current| object.answer(200, current));
        if answer.is_some() {
            object.push(removed);
        }
        Ok(Reply::Answer(answer.unwrap_or_else(Answer::empty)))
    }

    fn stores(
        &self,
        request: &Request,
        universe: &str,
        query: &Query,
        real: Option<&dyn Real>,
    ) -> Result<Reply> {
        let prefix = query.get("prefix").map_or("", String::as_str);
        self.list(request, &STORES, query, real, |state| {
            let mut stores = BTreeMap::new();
            for (key, object) in &state.objects {
                if key.universe == universe && key.store.starts_with(prefix) {
                    let updated = object.versions.last().map_or(0, |version| version.time);
                    let (first, last) = stores
                        .entry(key.store.as_str())
                        .or_insert((object.created, updated));
                    *first = object.created.min(*first);
                    *last = updated.max(*last);
                }
            }
            (!stores.is_empty()).then(|| {
                let hidden = stores.keys().map(|name| (*name).to_string()).collect();
                let local = stores
                    .into_iter()
                    .map(|(name, (first, last))| {
                        json!({"name": name, "createdTime": stamp(first), "updatedTime": stamp(last)})
                    })
                    .collect();
                (local, hidden)
            })
        })
    }

    fn keys(
        &self,
        request: &Request,
        universe: &str,
        query: &Query,
        real: Option<&dyn Real>,
    ) -> Result<Reply> {
        let store = given(query, "datastore")?;
        let prefix = query.get("prefix").map_or("", String::as_str);
        let without_removed = query
            .get("excludeDeleted")
            .is_some_and(|value| value.eq_ignore_ascii_case("true"));
        self.list(request, &KEYS, query, real, |state| {
            let changed = state
                .objects
                .iter()
                .filter(|(key, _)| key.universe == universe && key.store == store)
                .collect::<Vec<_>>();
            (!changed.is_empty()).then(|| {
                let mut local = changed
                    .iter()
                    .filter(|(key, object)| {
                        key.key.starts_with(prefix)
                            && !object.versions.is_empty()
                            && !(without_removed && object.current().is_none())
                    })
                    .map(|(key, _)| key.key.as_str())
                    .collect::<Vec<_>>();
                local.sort_unstable();
                (
                    local.into_iter().map(Value::from).collect(),
                    changed.iter().map(|(key, _)| key.key.clone()).collect(),
                )
            })
        })
    }

    fn versions(
        &self,
        request: &Request,
        key: &ObjectKey,
        query: &Query,
        real: Option<&dyn Real>,
    ) -> Result<Reply> {
        let descending = query
            .get("sortOrder")
            .is_some_and(|order| order.eq_ignore_ascii_case("descending"));
        let bound = |name: &str| query.get(name).and_then(|time| moment(time));
        let (start, end) = (bound("startTime"), bound("endTime"));
        let kind = if descending { &NEWEST } else { &OLDEST };
        self.list(request, kind, query, real, |state| {
            let object = state.objects.get(key)?;
            let mut local = object
                .versions
                .iter()
                .filter(|version| {
                    start.is_none_or(|start| version.time >= start)
                        && end.is_none_or(|end| version.time <= end)
                })
                .map(|version| {
                    json!({
                        "version": version.id,
                        "createdTime": stamp(version.time),
                        "deleted": version.body.is_none(),
                        "contentLength": version.body.as_ref().map_or(0, Vec::len),
                    })
                })
                .collect::<VecDeque<_>>();
            if descending {
                local.make_contiguous().reverse();
            }
            let ids = object.versions.iter().map(|version| &version.id);
            Some((local, ids.chain(&object.removed).cloned().collect()))
        })
    }

    fn sorted(
        &self,
        request: &Request,
        universe: &str,
        action: &[&str],
        query: &Query,
        real: Option<&dyn Real>,
    ) -> Result<Reply> {
        let method = request.method.as_str();
        if let ("POST", ["multi-get"]) = (method, action) {
            return self.multi_get(request, universe, real);
        }
        let store = |key: &str| {
            Ok::<_, anyhow::Error>(NumberKey {
                universe: universe.to_string(),
                scope: query.get("scope").cloned().unwrap_or_default(),
                store: given(query, "key")?.to_string(),
                key: self.key_of_user(key),
            })
        };
        if let ("GET", ["list"]) = (method, action) {
            return self.numbers(request, &store("")?, query, real);
        }
        let asked = given(query, "target")?;
        let key = store(asked)?;
        self.state
            .lock_recover()
            .use_key(&key.store, &key.scope, asked, true);
        if let ("GET", []) = (method, action) {
            let state = self.state.lock_recover();
            return Ok(state.numbers.get(&key).map_or_else(
                || untouched(real, Answer::empty()),
                |number| Reply::Answer(number.answer(200)),
            ));
        }
        if !matches!((method, action), ("POST", [] | ["increment"] | ["remove"])) {
            return Ok(Reply::Refused);
        }
        if !action.is_empty() {
            self.touch_number(&key, real)?;
        }
        let mut state = self.state.lock_recover();
        let usn = format!("renium-{}", state.next_id());
        let number = state.numbers.entry(key).or_default();
        let answer = match action {
            ["remove"] => {
                let answer = number.answer(200);
                number.value = None;
                number.usn = Some(usn);
                return Ok(Reply::Answer(answer));
            }
            ["increment"] => {
                let Some(sum) = add(number.value.as_ref(), given(query, "by")?) else {
                    return Ok(Reply::Answer(Answer::error(
                        400,
                        "the value is not a number",
                    )));
                };
                number.value = Some(sum.clone());
                json!({"usn": usn, "value": sum})
            }
            _ => {
                let expected = query.get("usn").filter(|usn| !usn.is_empty());
                if let (Some(expected), Some(_), Some(current)) =
                    (expected, &number.value, &number.usn)
                    && expected != current
                {
                    return Ok(Reply::Answer(number.answer(409)));
                }
                let value = serde_json::from_slice::<Value>(&request.body)?;
                ensure!(value.is_number(), "the value is not a number");
                number.value = Some(value);
                json!({"usn": usn})
            }
        };
        number.usn = Some(usn);
        Ok(Reply::Answer(Answer::json(200, &answer)))
    }

    fn touch_number(&self, key: &NumberKey, real: Option<&dyn Real>) -> Result<()> {
        if !self.state.lock_recover().numbers.contains_key(key) {
            let value = number(real.map_or(Ok(Value::Null), |real| real.number(key))?)?;
            let mut state = self.state.lock_recover();
            let read = Number { value, usn: None };
            state.numbers.entry(key.clone()).or_insert(read);
        }
        Ok(())
    }

    fn multi_get(
        &self,
        request: &Request,
        universe: &str,
        real: Option<&dyn Real>,
    ) -> Result<Reply> {
        let asked = serde_json::from_slice::<Value>(&request.body)?;
        let mut entries = Vec::new();
        for row in asked["keys"].as_array().context("the keys are missing")? {
            let text = |name: &str| row[name].as_str().unwrap_or_default().to_string();
            let asked = text("target");
            let key = NumberKey {
                universe: universe.to_string(),
                scope: text("scope"),
                store: text("key"),
                key: self.key_of_user(&asked),
            };
            let local = self
                .state
                .lock_recover()
                .numbers
                .get(&key)
                .map(|number| (number.value.clone(), number.mark()));
            let (value, usn) = match (local, real) {
                (Some(local), _) => local,
                (None, Some(real)) => {
                    let host = request.target.split('/').next().unwrap_or_default();
                    (
                        number(real.get(&key.address(host)?)?)?,
                        REAL_USN.to_string(),
                    )
                }
                (None, None) => continue,
            };
            if let Some(value) = value {
                entries.push(json!({"key": key.store, "scope": key.scope, "target": asked, "value": value, "usn": usn}));
            }
        }
        Ok(Reply::Answer(Answer::json(
            200,
            &json!({"entries": entries}),
        )))
    }

    fn numbers(
        &self,
        request: &Request,
        store: &NumberKey,
        query: &Query,
        real: Option<&dyn Real>,
    ) -> Result<Reply> {
        let largest_first = query
            .get("direction")
            .is_some_and(|direction| direction.eq_ignore_ascii_case("dsc"));
        let bound = |name: &str| query.get(name).and_then(|value| value.parse::<f64>().ok());
        let (least, most) = (bound("minValue"), bound("maxValue"));
        let kind = if largest_first { &LARGEST } else { &SMALLEST };
        self.list(request, kind, query, real, |state| {
            let changed = state
                .numbers
                .iter()
                .filter(|(key, _)| {
                    (&key.universe, &key.scope, &key.store)
                        == (&store.universe, &store.scope, &store.store)
                })
                .collect::<Vec<_>>();
            (!changed.is_empty()).then(|| {
                let mut local = changed
                    .iter()
                    .filter_map(|(key, number)| {
                        let value = number.value.as_ref()?;
                        let size = value.as_f64()?;
                        (least.is_none_or(|least| size >= least)
                            && most.is_none_or(|most| size <= most))
                        .then(|| json!({"target": key.key, "value": value, "usn": number.mark()}))
                    })
                    .collect::<Vec<_>>();
                local.sort_by(|a, b| {
                    let order = amount(a, "value")
                        .total_cmp(&amount(b, "value"))
                        .then_with(|| a["target"].as_str().cmp(&b["target"].as_str()));
                    if largest_first {
                        order.reverse()
                    } else {
                        order
                    }
                });
                (
                    local.into(),
                    changed.iter().map(|(key, _)| key.key.clone()).collect(),
                )
            })
        })
    }

    fn list(
        &self,
        request: &Request,
        kind: &'static ListKind,
        query: &Query,
        real: Option<&dyn Real>,
        changed: impl FnOnce(&State) -> Option<(VecDeque<Value>, HashSet<String>)>,
    ) -> Result<Reply> {
        let cursor = query
            .get("exclusiveStartKey")
            .filter(|cursor| !cursor.is_empty());
        let found = {
            let state = self.state.lock_recover();
            match cursor {
                Some(cursor) => state.listings.get(cursor).cloned(),
                None => changed(&state).map(|(local, hidden)| Listing {
                    kind,
                    url: format!("https://{}", request.target),
                    size: query
                        .get(kind.size)
                        .and_then(|size| size.parse().ok())
                        .unwrap_or(50),
                    local,
                    hidden,
                    real: VecDeque::new(),
                    next: real.map(|_| String::new()),
                }),
            }
        };
        let Some(mut listing) = found else {
            return Ok(untouched(
                real,
                Answer::json(200, &json!({(kind.rows): []})),
            ));
        };
        let mut answer = json!({(kind.rows): listing.page(real)?});
        if !listing.is_done() {
            let mut state = self.state.lock_recover();
            let cursor = format!("renium-{}", state.next_id());
            answer[kind.cursor] = json!(cursor);
            state.listings.insert(cursor, listing);
        }
        Ok(Reply::Answer(Answer::json(200, &answer)))
    }
}

const REAL_USN: &str = "renium-real";

impl NumberKey {
    fn address(&self, host: &str) -> Result<String> {
        Ok(url::Url::parse_with_params(
            &format!("https://{host}/v1/persistence/sorted"),
            [
                ("scope", &self.scope),
                ("key", &self.store),
                ("target", &self.key),
            ],
        )?
        .into())
    }
}

impl Number {
    fn mark(&self) -> String {
        self.usn.clone().unwrap_or_else(|| REAL_USN.to_string())
    }

    fn answer(&self, status: u16) -> Answer {
        self.value.as_ref().map_or_else(Answer::empty, |value| {
            let mut answer = Answer::json(status, value);
            answer.headers.push(("Roblox-Usn", self.mark()));
            answer
        })
    }
}

struct ListKind {
    rows: &'static str,
    cursor: &'static str,
    size: &'static str,
    id: &'static str,
    local_first: fn(&Value, &Value) -> bool,
}

const STORES: ListKind = ListKind {
    rows: "datastores",
    cursor: "lastReturnedKey",
    size: "maxItemsToReturn",
    id: "name",
    local_first: |_, _| true,
};
const KEYS: ListKind = ListKind {
    rows: "keys",
    id: "",
    ..STORES
};
const NEWEST: ListKind = ListKind {
    rows: "versions",
    id: "version",
    local_first: |local, real| row_time(local) >= row_time(real),
    ..STORES
};
const OLDEST: ListKind = ListKind {
    local_first: |local, real| row_time(local) < row_time(real),
    ..NEWEST
};
const LARGEST: ListKind = ListKind {
    rows: "entries",
    cursor: "lastEvaluatedKey",
    size: "pageSize",
    id: "target",
    local_first: |local, real| amount(local, "value") > amount(real, "value"),
};
const SMALLEST: ListKind = ListKind {
    local_first: |local, real| amount(local, "value") < amount(real, "value"),
    ..LARGEST
};

#[derive(Clone)]
struct Listing {
    kind: &'static ListKind,
    url: String,
    size: usize,
    local: VecDeque<Value>,
    hidden: HashSet<String>,
    real: VecDeque<Value>,
    next: Option<String>,
}

impl Listing {
    fn page(&mut self, real: Option<&dyn Real>) -> Result<Vec<Value>> {
        let mut page = Vec::new();
        while page.len() < self.size {
            while self.real.is_empty()
                && let Some(after) = self.next.clone()
            {
                self.read_real(real.context("the real list ended early")?, &after)?;
            }
            let local_first = match (self.local.front(), self.real.front()) {
                (Some(local), Some(real)) => (self.kind.local_first)(local, real),
                (local, _) => local.is_some(),
            };
            let rows = if local_first {
                &mut self.local
            } else {
                &mut self.real
            };
            let Some(row) = rows.pop_front() else {
                break;
            };
            page.push(row);
        }
        Ok(page)
    }

    fn read_real(&mut self, real: &dyn Real, after: &str) -> Result<()> {
        let mut url = url::Url::parse(&self.url)?;
        if !after.is_empty() {
            url.query_pairs_mut()
                .append_pair("exclusiveStartKey", after);
        }
        let mut answer = real.get(url.as_str())?;
        let hidden = &self.hidden;
        let id = self.kind.id;
        if let Some(rows) = answer.get_mut(self.kind.rows).and_then(Value::as_array_mut) {
            self.real.extend(rows.drain(..).filter(|row| {
                let name = if id.is_empty() { row } else { &row[id] };
                !name.as_str().is_some_and(|name| hidden.contains(name))
            }));
        }
        self.next = answer[self.kind.cursor]
            .as_str()
            .filter(|cursor| !cursor.is_empty())
            .map(str::to_string);
        Ok(())
    }

    fn is_done(&self) -> bool {
        self.local.is_empty() && self.real.is_empty() && self.next.is_none()
    }
}

fn number(value: Value) -> Result<Option<Value>> {
    ensure!(
        value.is_null() || value.is_number(),
        "an ordered store holds numbers, not {value}"
    );
    Ok(Some(value).filter(|value| !value.is_null()))
}

fn untouched(real: Option<&dyn Real>, nothing: Answer) -> Reply {
    if real.is_some() {
        Reply::Real
    } else {
        Reply::Answer(nothing)
    }
}

pub(super) fn given<'a>(query: &'a Query, name: &str) -> Result<&'a str> {
    query
        .get(name)
        .map(String::as_str)
        .with_context(|| format!("the request has no {name}"))
}

fn add(current: Option<&Value>, by: &str) -> Option<Value> {
    let zero = json!(0);
    let current = current.unwrap_or(&zero);
    if let (Some(current), Ok(by)) = (current.as_i64(), by.parse::<i64>()) {
        return current.checked_add(by).map(Value::from);
    }
    Some(json!(current.as_f64()? + by.parse::<f64>().ok()?))
}

fn amount(row: &Value, field: &str) -> f64 {
    row[field].as_f64().unwrap_or_default()
}

fn row_time(row: &Value) -> u64 {
    row["createdTime"].as_str().and_then(moment).unwrap_or(0)
}

pub(super) fn now() -> u64 {
    u64::try_from(current_millis()).unwrap_or(u64::MAX)
}

fn stamp(time: u64) -> String {
    let second = crate::app::report::utc_stamp(UNIX_EPOCH + Duration::from_millis(time));
    format!("{}.{:03}Z", second.trim_end_matches('Z'), time % 1000)
}

fn moment(text: &str) -> Option<u64> {
    text.parse().ok().or_else(|| {
        let time: SystemTime = crate::project::publish::humantime_parse(text)?;
        let time = time.duration_since(UNIX_EPOCH).ok()?;
        u64::try_from((time.as_secs_f64() * 1000.0).round() as u128).ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const OBJECT: &str = "gamepersistence.roblox.com/v2/persistence/5/datastores/objects/object";
    const COINS: &str = "?datastore=Coins&objectKey=global/7";
    const SORTED: &str = "gamepersistence.roblox.com/v1/persistence/sorted";
    const TOP: &str = "?scope=global&key=Top&target=";

    #[derive(Default)]
    struct Live {
        objects: HashMap<String, Object>,
        numbers: HashMap<String, i64>,
        pages: HashMap<&'static str, Value>,
        broken: bool,
    }

    impl Real for Live {
        fn object(&self, key: &ObjectKey, _: Duration) -> Result<Object> {
            ensure!(!self.broken, "Studio is busy");
            Ok(self.objects.get(&key.key).cloned().unwrap_or_default())
        }

        fn number(&self, key: &NumberKey) -> Result<Value> {
            ensure!(!self.broken, "Studio is busy");
            Ok(json!(self.numbers.get(&key.key)))
        }

        fn get(&self, url: &str) -> Result<Value> {
            self.pages
                .iter()
                .find(|(end, _)| url.ends_with(**end))
                .map(|(_, page)| page.clone())
                .with_context(|| format!("unexpected read of {url}"))
        }
    }

    fn live() -> Live {
        Live {
            objects: HashMap::from([(
                "global/7".to_string(),
                Object {
                    created: 1_000,
                    versions: vec![Version {
                        id: "real-2".into(),
                        time: 5_000,
                        body: Some(b"40".to_vec()),
                        users: "[7]".into(),
                        attributes: r#"{"a":1}"#.into(),
                    }],
                    ..Object::default()
                },
            )]),
            numbers: HashMap::from([("7".to_string(), 40)]),
            ..Live::default()
        }
    }

    type Received = (u16, HashMap<&'static str, String>, String);

    fn send(
        stores: &Stores,
        real: Option<&dyn Real>,
        (method, target): (&str, &str),
        headers: &[(&str, &str)],
        body: &str,
    ) -> Result<Option<Received>> {
        let request = Request {
            method: method.into(),
            target: target.into(),
            headers: headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
            body: body.as_bytes().to_vec(),
        };
        Ok(match stores.answer(&request, real)? {
            Reply::Real => None,
            Reply::Refused => Some((400, HashMap::new(), String::new())),
            Reply::Answer(answer) => Some((
                answer.status,
                answer.headers.into_iter().collect(),
                String::from_utf8(answer.body)?,
            )),
        })
    }

    fn body(
        stores: &Stores,
        real: Option<&dyn Real>,
        method: &str,
        target: &str,
        body: &str,
    ) -> Value {
        let (status, _, text) = send(stores, real, (method, target), &[], body)
            .unwrap()
            .unwrap_or_else(|| panic!("{target} was sent to the real store"));
        assert!(status < 300, "{target} answered {status} {text}");
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }

    #[test]
    fn a_key_is_real_until_its_first_write_and_local_after_it() {
        let (stores, live) = (Stores::default(), live());
        let real: Option<&dyn Real> = Some(&live);
        let target = format!("{OBJECT}{COINS}");
        assert!(
            send(&stores, real, ("GET", &target), &[], "")
                .unwrap()
                .is_none()
        );

        let stale = send(
            &stores,
            real,
            ("POST", &target),
            &[("if-match", "real-1")],
            "1",
        );
        let (status, headers, text) = stale.unwrap().unwrap();
        assert_eq!((status, text.as_str()), (412, "40"));
        assert_eq!(headers["ETag"], "\"real-2\"");
        assert_eq!(
            headers["Roblox-Object-Created-Time"],
            "1970-01-01T00:00:01.000Z"
        );
        assert_eq!(headers["Roblox-Object-Userids"], "[7]");

        let write = send(
            &stores,
            real,
            ("POST", &target),
            &[("if-match", "\"real-2\"")],
            "50",
        );
        let written = serde_json::from_str::<Value>(&write.unwrap().unwrap().2).unwrap();
        assert_eq!(written["objectCreatedTime"], "1970-01-01T00:00:01.000Z");
        let read = send(&stores, real, ("GET", &target), &[], "")
            .unwrap()
            .unwrap();
        assert_eq!((read.0, read.2.as_str()), (200, "50"));
        assert_eq!(
            read.1["Roblox-Object-Version-Id"],
            written["version"].as_str().unwrap()
        );
        let taken = send(
            &stores,
            real,
            ("POST", &target),
            &[("if-none-match", "*")],
            "1",
        );
        assert_eq!(taken.unwrap().unwrap().0, 412);

        let old = format!("{target}&version=real-2");
        assert_eq!(body(&stores, real, "GET", &old, ""), 40);
        let older = format!("{target}&version=real-1");
        assert!(
            send(&stores, real, ("GET", &older), &[], "")
                .unwrap()
                .is_none()
        );
        let earlier = format!("{target}&versionCurrentTime=6000");
        assert_eq!(body(&stores, real, "GET", &earlier, ""), 40);

        assert_eq!(body(&stores, real, "DELETE", &target, ""), 50);
        assert_eq!(
            send(&stores, real, ("GET", &target), &[], "")
                .unwrap()
                .unwrap()
                .0,
            204
        );
        assert_eq!(
            send(&stores, real, ("DELETE", &target), &[], "")
                .unwrap()
                .unwrap()
                .0,
            204
        );

        for (save, answered) in [
            (r#"Coins/7={"Gold":5}"#, (200, r#"{"Gold":5}"#)),
            ("Coins/7=null", (204, "")),
        ] {
            stores.seed("5", &crate::cli::seed_argument(save).unwrap());
            let read = send(&stores, real, ("GET", &target), &[], "");
            let (status, _, text) = read.unwrap().unwrap();
            assert_eq!((status, text.as_str()), answered, "{save}");
        }
    }

    #[test]
    fn every_key_and_badge_the_game_touches_is_known() {
        let (stores, live) = (Stores::default(), live());
        let real: Option<&dyn Real> = Some(&live);
        for (method, target) in [
            ("GET", format!("{OBJECT}{COINS}")),
            ("POST", format!("{OBJECT}{COINS}")),
            (
                "GET",
                format!("{OBJECT}?datastore=renium-probe&objectKey=global/7"),
            ),
            ("GET", format!("{SORTED}{TOP}7")),
        ] {
            send(&stores, real, (method, &target), &[], "1").unwrap();
        }
        let key = |store: &str, ordered| {
            let global = "global".to_string();
            (store.to_string(), global, "7".to_string(), ordered)
        };
        assert_eq!(stores.used(), [key("Coins", false), key("Top", true)]);
        stores.seed("5", &crate::cli::seed_argument("Pets/7=1").unwrap());
        assert_eq!(stores.used()[1], key("Pets", false));
        let players = ["7".to_string(), "71".to_string()];
        assert_eq!(stores.unread(&players), ["71"]);
        stores.play_as(None);
        assert!(stores.unread(&players).is_empty());

        let award = "badges.roblox.com/v1/users/7/badges/50/award-badge";
        for expected in [200, 409] {
            let answer = send(&stores, real, ("POST", award), &[], "").unwrap();
            assert_eq!(answer.unwrap().0, expected);
        }
        assert!(stores.badges().iter().eq(["7/50"]));
    }

    #[test]
    fn the_first_of_several_test_players_has_the_saves_of_the_user() {
        let (stores, live) = (Stores::default(), live());
        let real: Option<&dyn Real> = Some(&live);
        stores.play_as(Some("7".into()));
        let first = format!("{OBJECT}{}", COINS.replace("/7", "/-1"));
        assert_eq!(stores.real_target(&first), {
            let mut url = url::Url::parse(&format!("https://{OBJECT}{COINS}")).unwrap();
            let pairs = url.query_pairs().into_owned().collect::<Vec<_>>();
            url.query_pairs_mut().clear().extend_pairs(pairs);
            url[url::Position::BeforeHost..].to_string()
        });
        assert!(
            send(&stores, real, ("GET", &first), &[], "")
                .unwrap()
                .is_none()
        );
        body(&stores, real, "POST", &first, "55");
        stores.play_as(None);
        let alone = format!("{OBJECT}{COINS}");
        assert_eq!(body(&stores, real, "GET", &alone, ""), 55);
        assert_eq!(stores.real_target(&first), first);
        stores.play_as(Some("7".into()));
        for (key, own) in [
            ("global/Player_-1", "global/Player_7"),
            ("global/Player--1-slot-1", "global/Player-7-slot-1"),
            ("global/Player_-12", "global/Player_-12"),
            ("global/season-1", "global/season-1"),
        ] {
            assert_eq!(stores.key_of_user(key), own);
        }
    }

    #[test]
    fn numbers_grow_from_their_real_value() {
        let (stores, live) = (Stores::default(), live());
        let real: Option<&dyn Real> = Some(&live);
        let by = |by| format!("{OBJECT}/increment{COINS}&incrementBy={by}");
        assert_eq!(body(&stores, real, "POST", &by(5), ""), 45);
        assert_eq!(body(&stores, real, "POST", &by(-50), ""), -5);
        let sorted = format!("{SORTED}/increment{TOP}7&by=2");
        assert_eq!(body(&stores, real, "POST", &sorted, "")["value"], 42);
        body(
            &stores,
            real,
            "POST",
            &format!("{OBJECT}{COINS}"),
            "\"text\"",
        );
        let (status, ..) = send(&stores, real, ("POST", &by(1)), &[], "")
            .unwrap()
            .unwrap();
        assert_eq!(status, 400);
    }

    #[test]
    fn several_numbers_read_at_once_hold_the_changed_and_the_real_ones() {
        let stores = Stores::default();
        let live = Live {
            pages: HashMap::from([
                ("key=Top&target=8", json!(9)),
                ("key=Top&target=9", Value::Null),
            ]),
            ..live()
        };
        let real: Option<&dyn Real> = Some(&live);
        let sorted = format!("{SORTED}/increment{TOP}7&by=2");
        body(&stores, real, "POST", &sorted, "");
        let key = |target: &str| json!({"key": "Top", "scope": "global", "target": target});
        let keys = ["7", "8", "9"].map(key);
        let asked = json!({"keys": keys}).to_string();
        let read = |real| {
            let told = body(
                &stores,
                real,
                "POST",
                &format!("{SORTED}/multi-get"),
                &asked,
            );
            let entries = told["entries"].as_array().unwrap().clone();
            let of = |entry: &Value| (entry["target"].clone(), entry["value"].clone());
            Vec::from_iter(entries.iter().map(of))
        };
        let changed = (json!("7"), json!(42));
        assert_eq!(read(real), [changed.clone(), (json!("8"), json!(9))]);
        assert_eq!(read(None), [changed]);
    }

    #[test]
    fn lists_mix_changed_rows_into_the_real_ones() {
        let stores = Stores::default();
        let mut live = live();
        let list = "gamepersistence.roblox.com/v2/persistence/5/datastores";
        live.pages = HashMap::from([
            (
                "maxItemsToReturn=2",
                json!({"keys": ["global/1", "global/7"], "lastReturnedKey": "next"}),
            ),
            (
                "exclusiveStartKey=next",
                json!({"keys": ["global/8"], "lastReturnedKey": ""}),
            ),
            (
                "datastores?prefix=C",
                json!({"datastores": [{"name": "Coins"}, {"name": "Cars"}]}),
            ),
            (
                "sortOrder=Descending",
                json!({"versions": [{"version": "real-2"}, {"version": "real-1", "createdTime": "1970-01-01T00:00:02Z"}]}),
            ),
        ]);
        let real: Option<&dyn Real> = Some(&live);
        let keys = format!("{list}/objects?datastore=Coins&maxItemsToReturn=2");
        assert!(
            send(&stores, real, ("GET", &keys), &[], "")
                .unwrap()
                .is_none()
        );
        body(&stores, real, "POST", &format!("{OBJECT}{COINS}"), "50");
        let first = body(&stores, real, "GET", &keys, "");
        assert_eq!(first["keys"], json!(["global/7", "global/1"]));
        let cursor = first["lastReturnedKey"].as_str().unwrap();
        for _ in 0..2 {
            let second = body(
                &stores,
                real,
                "GET",
                &format!("{keys}&exclusiveStartKey={cursor}"),
                "",
            );
            assert_eq!(second, json!({"keys": ["global/8"]}));
        }
        let names = body(&stores, real, "GET", &format!("{list}?prefix=C"), "");
        assert_eq!(names["datastores"][0]["name"], "Coins");
        assert_eq!(names["datastores"][1], json!({"name": "Cars"}));
        assert_eq!(names["datastores"].as_array().unwrap().len(), 2);
        let versions = format!("{OBJECT}/versions{COINS}&sortOrder=Descending");
        let versions = body(&stores, real, "GET", &versions, "");
        let ids = versions["versions"].as_array().unwrap();
        assert_eq!(ids.len(), 3);
        assert_eq!(
            (&ids[1]["version"], &ids[2]["version"]),
            (&json!("real-2"), &json!("real-1"))
        );

        body(&stores, real, "DELETE", &format!("{OBJECT}{COINS}"), "");
        let present = body(
            &stores,
            None,
            "GET",
            &format!("{keys}&excludeDeleted=true"),
            "",
        );
        assert_eq!(present, json!({"keys": []}));
    }

    #[test]
    fn a_leaderboard_ranks_changed_scores_among_the_real_ones() {
        let stores = Stores::default();
        let mut live = live();
        let entry = |target: &str, value| json!({"target": target, "value": value, "usn": "x"});
        live.pages = HashMap::from([
            (
                "direction=dsc",
                json!({"entries": [entry("1", 90), entry("7", 40)], "lastEvaluatedKey": "next"}),
            ),
            (
                "exclusiveStartKey=next",
                json!({"entries": [entry("2", 30)]}),
            ),
        ]);
        let real: Option<&dyn Real> = Some(&live);
        let list = format!("{SORTED}/list?scope=global&key=Top&pageSize=2&direction=dsc");
        assert!(
            send(&stores, real, ("GET", &list), &[], "")
                .unwrap()
                .is_none()
        );
        let usn = body(
            &stores,
            real,
            "POST",
            &format!("{SORTED}{TOP}7&usn=whatever"),
            "60",
        )["usn"]
            .clone();
        body(&stores, real, "POST", &format!("{SORTED}{TOP}3"), "10");
        let ranked = |page: &Value| {
            page["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| {
                    (
                        row["target"].as_str().unwrap().to_string(),
                        row["value"].as_i64().unwrap(),
                    )
                })
                .collect::<Vec<_>>()
        };
        let first = body(&stores, real, "GET", &list, "");
        assert_eq!(
            ranked(&first),
            [("1".to_string(), 90), ("7".to_string(), 60)]
        );
        let next = format!(
            "{list}&exclusiveStartKey={}",
            first["lastEvaluatedKey"].as_str().unwrap()
        );
        let second = body(&stores, real, "GET", &next, "");
        assert_eq!(
            ranked(&second),
            [("2".to_string(), 30), ("3".to_string(), 10)]
        );
        assert!(second.get("lastEvaluatedKey").is_none());

        let stale = send(
            &stores,
            real,
            ("POST", &format!("{SORTED}{TOP}7&usn=old")),
            &[],
            "1",
        );
        let (status, headers, text) = stale.unwrap().unwrap();
        assert_eq!((status, text.as_str()), (409, "60"));
        assert_eq!(headers["Roblox-Usn"], usn.as_str().unwrap());
        assert_eq!(
            body(&stores, real, "POST", &format!("{SORTED}/remove{TOP}7"), ""),
            60
        );
        let gone = send(&stores, real, ("GET", &format!("{SORTED}{TOP}7")), &[], "");
        assert_eq!(gone.unwrap().unwrap().0, 204);
    }

    #[test]
    fn no_request_that_can_write_is_ever_left_to_the_real_store() {
        let mut live = live();
        for broken in [false, true] {
            live.broken = broken;
            let real: Option<&dyn Real> = Some(&live);
            for method in ["POST", "PUT", "PATCH", "DELETE", "HEAD"] {
                for target in [
                    format!("{OBJECT}{COINS}"),
                    format!("{OBJECT}{COINS}&version=real-1"),
                    format!("{OBJECT}/increment{COINS}&incrementBy=1"),
                    format!("{OBJECT}/locks/refresh{COINS}"),
                    format!("{SORTED}{TOP}7"),
                    format!("{SORTED}/increment{TOP}7&by=1"),
                    format!("{SORTED}/remove{TOP}7"),
                    "gamepersistence.roblox.com/v3/anything".to_string(),
                    "apis.roblox.com/datastores/v1/universes/5/standard-datastores".to_string(),
                    "apis.roblox.com/ums-service/distributed-counter/v1/increment".to_string(),
                ] {
                    let reply = send(&Stores::default(), real, (method, &target), &[], "1");
                    assert!(
                        !matches!(reply, Ok(None)),
                        "{method} {target} was let through"
                    );
                }
            }
        }
        for target in [
            "gamepersistence.roblox.com/v3/anything",
            "gamepersistence.roblox.com/",
        ] {
            let reply = send(&Stores::default(), Some(&live), ("GET", target), &[], "");
            assert_eq!(reply.unwrap().unwrap().0, 400);
        }
    }

    #[test]
    fn a_save_is_kept_where_studio_does_not_tell_what_it_replaces() {
        let mut live = live();
        live.broken = true;
        let real: Option<&dyn Real> = Some(&live);
        let target = format!("{OBJECT}{COINS}");
        for given in [
            None,
            Some(("if-match", "real-2")),
            Some(("if-none-match", "*")),
        ] {
            let stores = Stores::default();
            let save = |given: &[_], text| send(&stores, real, ("POST", &target), given, text);
            let given = given.into_iter().collect::<Vec<_>>();
            assert_eq!(save(&given, "50").unwrap().unwrap().0, 200, "{given:?}");
            assert_eq!(body(&stores, real, "GET", &target, ""), 50);
            // From then on the copy knows what the game changes.
            let late = save(&[("if-match", "real-2")], "60").unwrap().unwrap();
            assert_eq!((late.0, late.2.as_str()), (412, "50"));
        }
        let stores = Stores::default();
        let score = format!("{SORTED}{TOP}7");
        body(&stores, real, "POST", &format!("{score}&usn=real"), "60");
        assert_eq!(body(&stores, real, "GET", &score, ""), 60);
        for change in [
            format!("{OBJECT}/increment{COINS}&incrementBy=1"),
            format!("{SORTED}/increment{TOP}8&by=1"),
        ] {
            assert!(send(&stores, real, ("POST", &change), &[], "").is_err());
        }
    }

    #[test]
    fn a_place_without_real_data_starts_empty() {
        let stores = Stores::default();
        let list = "gamepersistence.roblox.com/v2/persistence/0/datastores";
        assert_eq!(
            body(&stores, None, "GET", list, ""),
            json!({"datastores": []})
        );
        let target = format!("{OBJECT}{COINS}");
        assert_eq!(
            send(&stores, None, ("GET", &target), &[], "")
                .unwrap()
                .unwrap()
                .0,
            204
        );
        let access = "develop.roblox.com/v1/universes/0/configuration";
        assert_eq!(
            body(&stores, None, "GET", access, ""),
            json!({"isStudioAccessToApisAllowed": true})
        );
        body(&stores, None, "POST", &target, r#"{"Coins":5}"#);
        assert_eq!(body(&stores, None, "GET", &target, ""), json!({"Coins": 5}));
        assert_eq!(stores.changed(), 1);
    }

    #[test]
    fn memory_stores_keep_maps_and_queues() {
        let stores = Stores::default();
        let at = |kind: &str, action: &str, rest: &str| {
            format!(
                "apis.roblox.com/ums-service/studio/{kind}/v1/{action}?universeId=5&name=A{rest}"
            )
        };
        let item = at("hash-map", "item", "&key=k");
        assert_eq!(
            send(&stores, None, ("GET", &item), &[], "")
                .unwrap()
                .unwrap()
                .0,
            204
        );
        let first = body(
            &stores,
            None,
            "POST",
            &item,
            r#"{"data":1,"expires":60000}"#,
        );
        let stale = format!(
            r#"{{"data":3,"expires":60000,"expect":"{}"}}"#,
            first["usn"].as_str().unwrap()
        );
        body(
            &stores,
            None,
            "POST",
            &item,
            r#"{"data":2,"expires":60000}"#,
        );
        let (status, _, text) = send(&stores, None, ("POST", &item), &[], &stale)
            .unwrap()
            .unwrap();
        assert_eq!(status, 409);
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["data"], 2);
        let elsewhere = send(
            &stores,
            None,
            ("GET", &item),
            &[("rbx-memorystore-scope", "b")],
            "",
        );
        assert_eq!(elsewhere.unwrap().unwrap().0, 204);
        body(&stores, None, "POST", &item, r#"{"data":2,"expires":0}"#);
        assert_eq!(
            body(
                &stores,
                None,
                "GET",
                &at("hash-map", "keys", "&count=9&cursor="),
                ""
            )["keys"],
            json!([])
        );

        for (key, sort) in [
            ("a", "3"),
            ("b", "\"x\""),
            ("c", "1"),
            ("d", "null"),
            ("e", "null"),
        ] {
            let value = format!(r#"{{"data":0,"expires":60000,"sortKey":{sort}}}"#);
            body(
                &stores,
                None,
                "POST",
                &at("sorted-map", "item", &format!("&key={key}")),
                &value,
            );
        }
        for (ascending, lower, upper, keys) in [
            (true, "{}", "{}", "cabde"),
            (false, "{}", "{}", "edbac"),
            (true, r#"{"key":"d"}"#, "{}", "e"),
            (true, r#"{"sortKey":3}"#, "{}", "bde"),
            (true, "{}", r#"{"key":"e"}"#, "cabd"),
            (
                false,
                r#"{"key":"c","sortKey":1}"#,
                r#"{"sortKey":"x"}"#,
                "a",
            ),
        ] {
            let range = format!(
                r#"{{"ascending":{ascending},"count":9,"lowerBound":{lower},"upperBound":{upper}}}"#
            );
            let found = body(
                &stores,
                None,
                "POST",
                &at("sorted-map", "item/range", ""),
                &range,
            );
            let rows = found["items"].as_array().unwrap();
            assert!(rows.iter().all(|row| row.get("sortKey").is_some()));
            let found = rows.iter().map(|row| row["key"].as_str().unwrap());
            assert_eq!(found.collect::<String>(), keys, "{range}");
        }

        for (data, priority) in [(1, 0), (2, 5), (3, 0)] {
            let value = format!(r#"{{"data":{data},"priority":{priority},"expires":60000}}"#);
            body(&stores, None, "POST", &at("queue", "add", ""), &value);
        }
        let read = at(
            "queue",
            "read",
            "&count=2&allOrNothing=true&waitTimeout=0&invisibilityTimeout=30000",
        );
        let taken = body(&stores, None, "POST", &read, "");
        assert_eq!(taken["data"], json!([2, 1]));
        assert_eq!(
            send(&stores, None, ("POST", &read), &[], "")
                .unwrap()
                .unwrap()
                .0,
            204
        );
        let size =
            |flag| body(&stores, None, "GET", &at("queue", "size", flag), "")["size"].clone();
        assert_eq!(
            (
                size("&excludeInvisible=true"),
                size("&excludeInvisible=false")
            ),
            (json!(1), json!(3))
        );
        body(
            &stores,
            None,
            "POST",
            &at(
                "queue",
                "remove",
                &format!("&id={}", taken["id"].as_str().unwrap()),
            ),
            "",
        );
        assert_eq!(size(""), 1);
    }
}
