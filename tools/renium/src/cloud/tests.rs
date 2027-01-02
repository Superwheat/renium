//! `rbx oc` as it is typed, against a Roblox that only these tests have.
use anyhow::Result;
use clap::Parser as _;
use serde_json::{Value, json};

use crate::tests::support::{KEY_ENV, runs_for_a_new_user, temp_dir};
use crate::tests::web::{Answer, Asked, Web};

/// Whether the calling test runs by itself, for a new user who has one key.
fn alone(test: &str) -> bool {
    runs_for_a_new_user(&format!("cloud::tests::{test}"))
}

fn parsed(words: &[&str]) -> super::command::OpenCloudArgs {
    let typed = [&["rbx", "oc"][..], words].concat();
    match crate::cli::Cli::try_parse_from(typed).unwrap().command {
        crate::cli::Commands::OpenCloud(args) => args,
        _ => unreachable!(),
    }
}

/// `rbx oc` without a key.
fn keyless(words: &[&str]) -> Result<Value> {
    super::command::result(parsed(words), None)
}

/// `rbx oc` with the key of the new user, for universe 10 and its place 20.
fn oc(words: &[&str]) -> Result<Value> {
    let game = ["--universe", "10", "--place-id", "20"];
    keyless(&[words, &["--key-env", KEY_ENV], &game].concat())
}

fn refused(result: Result<Value>) -> String {
    format!("{:#}", result.unwrap_err())
}

/// A web that has one answer for the address that ends with each name.
fn web<const N: usize>(pages: [(&'static str, Value); N]) -> Web {
    Web::saying(move |asked| {
        let mut pages = pages.iter();
        let page = pages.find(|(end, _)| asked.address.ends_with(end));
        page.map(|(_, body)| body.clone().into())
    })
}

/// What Studio's own tools answer to `rbx oc` without a key, and the record of
/// what they were asked in `ASKED`.
fn studio_that_sends(operation: u16, parameters: &Value) -> Value {
    assert_eq!(operation, crate::automation::op::STUDIO_TOOL);
    if parameters["games"] == true {
        let game = |id: u64, name: &str| json!({ "universeId": id, "name": name });
        return json!({ "games": [game(1, "Ann's Obby"), game(2, "Tycoon")] });
    }
    let arguments = &parameters["arguments"];
    ASKED.with_borrow_mut(|asked| asked.push(arguments.clone()));
    let said = |text: &str| json!({ "text": format!("GET https://apis.roblox.com -> {text}") });
    let endpoint = arguments["endpoint"].as_str();
    match (
        parameters["tool"].as_str(),
        endpoint.map(|path| path.trim_end_matches('?')),
    ) {
        (Some("get_permissions"), _) if arguments["experience_id"] != 10 => json!({
            "daemonRefuses": "The open place isn't published. Publish it first, or pass the experience_id of another experience",
        }),
        (Some("get_permissions"), _) => json!({ "result": { "experience": {
            "preset": "Custom",
            "permissions": [
                { "name": "universe:read", "allowed": true },
                { "name": "universe.place:write", "allowed": false },
            ],
        } } }),
        (_, Some("/cloud/v2/universes/10")) => said("200 OK\n\n{\"displayName\":\"Obby\"}"),
        (_, Some("/cloud/v2/universes/10/places/9")) => {
            json!({ "daemonRefuses": "GET https://apis.roblox.com -> 404 Not Found\n\n{}" })
        }
        (_, Some(path)) if path.ends_with(":restartServers") => {
            json!({ "daemonRefuses": "universe:write has not been granted for this game" })
        }
        // An answer other than 200 is an error of the tool.
        (_, Some(path)) if path.contains("/data-stores") => {
            json!({ "daemonRefuses": "GET https://apis.roblox.com -> 401 Unauthorized\n\n{}" })
        }
        _ => json!({ "daemonRefuses": format!("nobody expects {arguments}") }),
    }
}

std::thread_local! {
    static ASKED: std::cell::RefCell<Vec<Value>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[test]
fn without_a_key_the_open_studio_sends_what_its_user_allows() {
    if !alone("without_a_key_the_open_studio_sends_what_its_user_allows") {
        return;
    }
    let game = ["--universe", "10"];
    let without = |words: &[&str]| keyless(&[words, &game].concat());
    crate::daemon::TEST_DAEMON.set(Some(studio_that_sends));
    let read = without(&["universe", "get"]).unwrap();
    assert_eq!(read["displayName"], "Obby", "{read}");
    let asked = ASKED.take();
    assert_eq!((asked.len(), &asked[0]["method"]), (1, &json!("GET")));
    let may = without(&["key"]).unwrap();
    assert_eq!(may["allowed"], 1);
    assert_eq!(may["notAllowed"], json!(["universe.place:write"]));
    let of_no_game = refused(keyless(&["key"]));
    assert!(
        of_no_game.ends_with("or name another game with `--universe ID`"),
        "{of_no_game}"
    );
    let games = without(&["games"]).unwrap();
    assert_eq!(games["count"], 2, "{games}");
    let found = without(&["games", "anns obby"]).unwrap();
    assert_eq!(found["matches"][0]["universeId"], 1, "{found}");
    for (words, told) in [
        (&["universe", "restart"][..], "the user allows it in Studio"),
        (
            &["data", "stores"],
            "takes only an API key for this; `rbx oc key add NAME`",
        ),
        (
            &["request", "head", "/cloud/v2/universes/10"],
            "Studio takes no HEAD request",
        ),
        (
            &["request", "get", "/cloud/v2/universes/10/places/9"],
            "Roblox returned HTTP 404",
        ),
    ] {
        let error = refused(without(words));
        assert!(error.contains(told), "{words:?}: {error}");
    }
    ASKED.take();
    let words = [
        "request",
        "patch",
        "/cloud/v2/universes/10",
        "--field",
        "displayName=Tycoon",
    ];
    without(&words).unwrap();
    assert_eq!(ASKED.take()[0]["body"], r#"{"displayName":"Tycoon"}"#);
    crate::daemon::TEST_DAEMON.set(Some(|_, _| json!({ "daemonRefuses": "No Studio is open" })));
    let error = refused(without(&["universe", "get"]));
    assert!(
        error.contains("There is no API key") && error.contains("No Studio is open"),
        "{error}"
    );
    crate::daemon::TEST_DAEMON.set(None);
}

/// A web that has one answer after the other.
fn in_turn<const N: usize>(answers: [Answer; N]) -> Web {
    let mut answers = answers.into_iter();
    Web::saying(move |_| answers.next())
}

/// A new file with `content`, by its path.
fn written(name: &str, content: &[u8]) -> String {
    let file = temp_dir("cloud").join(name);
    std::fs::write(&file, content).unwrap();
    file.display().to_string()
}

fn key_of(asked: &Asked) -> Option<&str> {
    asked.header("x-api-key")
}

#[test]
fn a_limited_request_goes_on_and_a_failed_change_is_not_repeated() {
    if !alone("a_limited_request_goes_on_and_a_failed_change_is_not_repeated") {
        return;
    }
    let limited = || Answer::from((429, json!({}))).with("retry-after", "1");
    let send = ["universe", "message", "news", "hello"];
    for words in [&["secret", "list"][..], &send] {
        let web = in_turn([limited(), json!({ "ok": true }).into()]);
        oc(words).unwrap();
        let lines = web.lines();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0], lines[1]);
    }
    let web = in_turn([(503, json!({})).into(), json!({}).into()]);
    let told = refused(oc(&send));
    assert!(told.contains("HTTP 503"), "{told}");
    assert_eq!(web.asked().len(), 1);
}

#[test]
fn a_batch_tells_which_request_failed_and_what_went_through() {
    if !alone("a_batch_tells_which_request_failed_and_what_went_through") {
        return;
    }
    let _web = web([("/users/1", json!({ "id": "1" }))]);
    let batch = json!({ "requests": [
        { "method": "GET", "path": "/cloud/v2/users/1" },
        { "method": "GET", "path": "/cloud/v2/users/2" },
        { "method": "GET", "path": "/cloud/v2/users/3" },
    ] });
    let file = written("batch.json", batch.to_string().as_bytes());
    let told = refused(oc(&["batch", "--json", &file]));
    let failed = "Request 2 of 3, GET /cloud/v2/users/2: Roblox returned HTTP 404";
    assert!(told.starts_with(failed), "{told}");
    let (_, before) = told
        .split_once("The requests before it went through: ")
        .unwrap();
    let before: Value = serde_json::from_str(before).unwrap();
    assert_eq!(before.as_array().unwrap().len(), 1);
    assert_eq!(before[0]["body"], json!({ "id": "1" }));
}

#[test]
fn what_is_public_is_read_without_a_key() {
    if !alone("what_is_public_is_read_without_a_key") {
        return;
    }
    let web = web([
        ("universeIds=10", json!({ "data": [{ "id": 10 }] })),
        ("/usernames/users", json!({ "data": [{ "id": 42 }] })),
        ("", json!({ "data": [] })),
    ]);
    let read = |words: &[&str]| {
        keyless(words).unwrap_or_else(|error| panic!("{words:?}: {error:#}"));
        let asked = web.asked();
        assert!(asked.iter().all(|asked| key_of(asked).is_none()));
        asked.iter().map(Asked::line).collect::<Vec<_>>()
    };
    let games = "https://games.roblox.com/v1/games?universeIds=10";
    assert_eq!(
        read(&["request", "get", games]),
        ["GET games.roblox.com/v1/games?universeIds=10"]
    );
    let places = read(&["place", "list", "--universe", "10"]);
    assert!(places[0].contains("/v1/universes/10/places"), "{places:?}");
    let unset = [
        "place",
        "list",
        "--universe",
        "10",
        "--key-env",
        "NOBODY_SET_THIS",
    ];
    assert_eq!(read(&unset), places);
    let badges = read(&["badge", "list", "--universe", "10"]);
    assert!(badges[0].contains("/v1/universes/10/badges"), "{badges:?}");

    let batch = |paths: &[&str]| {
        let requests = paths.iter();
        let requests = requests.map(|path| json!({ "method": "GET", "path": path }));
        let batch = json!({ "requests": requests.collect::<Vec<_>>() });
        written("public.json", batch.to_string().as_bytes())
    };
    let unset = ["--key-env", "NOBODY_SET_THIS"];
    let public = batch(&[games, games]);
    let public = [&["batch", "--json", &public], &unset[..]].concat();
    assert_eq!(read(&public).len(), 2);
    let mixed = batch(&[games, "/cloud/v2/universes/10"]);
    let told = refused(keyless(
        &[&["batch", "--json", &mixed], &unset[..]].concat(),
    ));
    assert!(told.contains("NOBODY_SET_THIS is not set"), "{told}");
    assert!(web.asked().is_empty(), "asked before it had a key");
}

#[test]
fn a_request_ends_after_the_seconds_it_was_given() {
    if !alone("a_request_ends_after_the_seconds_it_was_given") {
        return;
    }
    let _slow = Web::saying(|_| {
        std::thread::sleep(std::time::Duration::from_secs(3));
        Some(json!({}).into())
    });
    let batch = json!({ "requests": [{
        "method": "POST", "path": "/cloud/v2/universes/10:restartServers", "body": {},
        "timeoutSeconds": 1,
    }] });
    let file = written("slow.json", batch.to_string().as_bytes());
    let began = std::time::Instant::now();
    let told = refused(oc(&["batch", "--json", &file]));
    // Windows says it in a sentence of its own.
    let says = if cfg!(windows) {
        "os error 10060"
    } else {
        "timed out"
    };
    assert!(told.contains(says), "{told}");
    assert!(began.elapsed().as_secs_f64() < 2.5, "{:?}", began.elapsed());
}

#[test]
fn a_username_stands_for_its_id() {
    if !alone("a_username_stands_for_its_id") {
        return;
    }
    let web = web([
        ("/usernames/users", json!({ "data": [{ "id": 42 }] })),
        ("", json!({ "id": "42" })),
    ]);
    for (typed, requests) in [("Ann", 2), ("42", 1), ("users/42", 1)] {
        oc(&["user", "get", typed]).unwrap();
        let asked = web.asked();
        assert_eq!(asked.len(), requests, "{typed}");
        let line = asked.last().unwrap().line();
        assert_eq!(line, "GET apis.roblox.com/cloud/v2/users/42");
    }
    drop(web);
    let _nobody = self::web([("/usernames/users", json!({ "data": [] }))]);
    assert_eq!(
        refused(oc(&["user", "get", "Nobody"])),
        "No Roblox user is named Nobody"
    );
}

/// A place as Roblox serves it.
fn place_bytes() -> Vec<u8> {
    use rbx_dom_weak::{InstanceBuilder, WeakDom};
    let part = InstanceBuilder::new("Part").with_name("Floor");
    let workspace = InstanceBuilder::new("Workspace").with_child(part);
    let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_child(workspace));
    let mut bytes = Vec::new();
    rbx_binary::to_writer(&mut bytes, &dom, dom.root().children()).unwrap();
    bytes
}

/// A Roblox with two experiences of a user's group, whose places it serves.
fn studio_of_ann(asked: &Asked) -> Option<Answer> {
    let (address, query) = asked
        .address
        .split_once('?')
        .unwrap_or((&asked.address, ""));
    let found = match address {
        "apis.roblox.com/api-keys/v1/introspect" => json!({
            "authorizedUserId": 7,
            "scopes": [{ "universeIds": ["11"] }, { "groupIds": [5] }],
        }),
        "apis.roblox.com/legacy-develop/v1/user/groups/canmanage" => {
            return Some((403, json!({})).into());
        }
        "groups.roblox.com/v1/users/7/groups/roles" => json!({ "data": [
            { "group": { "id": 6 }, "role": { "rank": 255 } },
            { "group": { "id": 8 }, "role": { "rank": 1 } },
        ] }),
        "develop.roblox.com/v1/universes/multiget" => json!({ "data": [
            { "id": 11, "name": "Key Game", "rootPlaceId": 110, "creatorName": "Ann" },
        ] }),
        "games.roblox.com/v2/users/7/games" => json!({ "data": [
            { "id": 14, "name": "Own Game", "rootPlace": { "id": 140 } },
        ] }),
        "games.roblox.com/v2/groups/5/gamesV2" if query.contains("cursor=next") => {
            json!({ "data": [
                { "id": 13, "name": "Sky Race 2", "rootPlace": { "id": 130 } },
            ] })
        }
        "games.roblox.com/v2/groups/5/gamesV2" => json!({
            "data": [{ "id": 12, "name": "🚗 [NEW] Sky Race!", "rootPlace": { "id": 120 },
                       "creator": { "name": "Team" } }],
            "nextPageCursor": "next",
        }),
        "games.roblox.com/v2/groups/6/gamesV2" => json!({ "data": [
            { "id": 11, "name": "Key Game", "rootPlace": { "id": 110 } },
        ] }),
        "apis.roblox.com/place-version-history-api/v1/120/history" => json!({
            "placeVersions": [
                { "version": 9, "isPublished": false },
                { "version": "8", "isPublished": true },
                { "version": 7, "isPublished": true },
            ],
        }),
        "apis.roblox.com/asset-delivery-api/v1/assetId/120/version/8"
        | "apis.roblox.com/asset-delivery-api/v1/assetId/120/version/3"
        | "apis.roblox.com/asset-delivery-api/v1/assetId/110/version/3" => {
            json!({ "location": "https://files.rbxcdn.com/place?token=SECRET" })
        }
        "apis.roblox.com/asset-delivery-api/v1/assetId/99" => json!({
            "errors": [{ "code": 403, "message": "User is not authorized to access Asset." }],
        }),
        "files.rbxcdn.com/place" => return Some(place_bytes().as_slice().into()),
        _ => return None,
    };
    Some(found.into())
}

#[test]
fn games_finds_what_the_key_reaches_by_a_name_as_people_type_it() {
    if !alone("games_finds_what_the_key_reaches_by_a_name_as_people_type_it") {
        return;
    }
    let web = Web::saying(studio_of_ann);
    let found = oc(&["games", "newskyrace"]).unwrap();
    let ids = |list: &Value| {
        let list = list.as_array().unwrap().iter();
        list.map(|game| game["universeId"].as_i64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&found["matches"]), [12], "{found}");
    // An exact name ends the search, so no further group is asked.
    let asked = web.lines();
    assert!(!asked.iter().any(|line| line.contains("/groups/6/gamesV2")));
    let found = oc(&["games", "skyrace"]).unwrap();
    assert_eq!(ids(&found["matches"]), [13, 12], "{found}");
    let all = oc(&["games"]).unwrap();
    assert_eq!(ids(&all["experiences"]), [11, 14, 13, 12], "{all}");
    assert_eq!(all["count"], 4);
    assert_eq!(all["experiences"][0]["creator"], "Ann", "{all}");
    // Group 8 is one the user only plays in.
    let asked = web.lines();
    let pages = |of: &str| asked.iter().filter(|line| line.contains(of)).count();
    // For two lists, one page of the one group and two of the other.
    assert_eq!(
        [pages("/groups/6/gamesV2"), pages("/groups/5/gamesV2")],
        [2, 4]
    );
    assert!(!asked.iter().any(|line| line.contains("/groups/8/")));
    oc(&["games"]).unwrap();
    let again = web.lines();
    assert!(
        !again.iter().any(|line| line.contains("gamesV2")),
        "a list made a moment ago is asked for again: {again:?}"
    );
    let told = refused(keyless(&["games", "--anonymous"]));
    assert_eq!(told, "cloud games requires an API key");
}

#[test]
fn fetch_downloads_the_published_version_of_a_game_by_its_name() {
    if !alone("fetch_downloads_the_published_version_of_a_game_by_its_name") {
        return;
    }
    let web = Web::saying(studio_of_ann);
    let root = temp_dir("fetch");
    let file = root.join("sub").join("race.rbxl");
    let named = |words: &[&str]| {
        let words = [&["fetch"][..], words, &["--key-env", KEY_ENV]].concat();
        keyless(&words)
    };
    let path = file.to_str().unwrap();
    let fetched = named(&["Sky Race", "-o", path]);
    let told = refused(fetched);
    assert!(told.contains("matches 2 experiences"), "{told}");
    let fetched = named(&["newskyrace", "-o", path]).unwrap();
    assert_eq!(
        (&fetched["version"], &fetched["placeId"]),
        (&json!(8), &json!(120))
    );
    assert_eq!(std::fs::read(&file).unwrap(), place_bytes());
    let download = web.asked().pop().unwrap();
    assert_eq!(download.line(), "GET files.rbxcdn.com/place?token=SECRET");
    assert_eq!(key_of(&download), None, "the file server gets the key");
    let older = named(&["--place-id", "120", "--version", "3", "-o", path]).unwrap();
    assert_eq!(older["version"], 3);
    assert!(!web.lines().iter().any(|line| line.contains("/history")));
    for experience in [&["--universe", "11"][..], &["11"]] {
        let fetched = named(&[experience, &["--version", "3", "-o", path]].concat()).unwrap();
        assert_eq!(fetched["placeId"], 110, "{experience:?}");
    }

    let project = root.join("race");
    let _root = crate::app::context::name_root_for_thread(project.clone());
    let words = ["newskyrace", "-r", project.to_str().unwrap()];
    let made = named(&words).unwrap();
    assert_eq!(made["imported"], true);
    for name in [
        "renium.project.jsonc",
        "instances/Workspace.renium",
        "AGENTS.md",
    ] {
        assert!(project.join(name).is_file(), "{name} is missing");
    }

    let told = refused(named(&["--place-id", "99", "-o", path]));
    assert!(
        told.contains("This API key may not read place 99") && told.contains("rbx oc key add NAME"),
        "{told}"
    );
    let told = refused(named(&["--place-id", "98", "-o", path]));
    assert!(told.contains("HTTP 404"), "{told}");
    assert!(!told.contains("SECRET"), "{told}");
}

#[test]
fn a_place_without_a_download_is_named() {
    if !alone("a_place_without_a_download_is_named") {
        return;
    }
    let _web = web([("/assetId/20", json!({ "requestId": "r" }))]);
    let file = temp_dir("no-download").join("a.rbxl");
    let told = refused(oc(&["fetch", "-o", file.to_str().unwrap()]));
    for part in [
        "place 20",
        "without a download location",
        "the place or the requested version may not exist",
    ] {
        assert!(told.contains(part), "{told}");
    }
    assert!(!file.exists());
}

#[test]
fn a_universe_comes_with_its_players_and_votes() {
    if !alone("a_universe_comes_with_its_players_and_votes") {
        return;
    }
    let web = web([
        ("/cloud/v2/universes/10", json!({ "displayName": "Race" })),
        (
            "/v1/games?universeIds=10",
            json!({ "data": [
                { "id": 9, "playing": 1 },
                { "id": 10, "playing": 5, "visits": 70, "updated": "2026-12-01" },
            ] }),
        ),
        (
            "/votes?universeIds=10",
            json!({ "data": [{ "id": 10, "upVotes": 3, "downVotes": 1 }] }),
        ),
    ]);
    assert_eq!(
        oc(&["universe"]).unwrap(),
        json!({
            "displayName": "Race", "playing": 5, "visits": 70, "updated": "2026-12-01",
            "upVotes": 3, "downVotes": 1,
        })
    );
    let asked = web.asked();
    assert_eq!(key_of(&asked[0]), Some("the-key"));
    assert!(asked[1..].iter().all(|asked| key_of(asked).is_none()));
}

#[test]
fn a_change_without_an_answer_says_what_it_did() {
    if !alone("a_change_without_an_answer_says_what_it_did") {
        return;
    }
    let web = web([("", json!({}))]);
    let done = json!({ "ok": true, "action": "restart", "universeId": 10 });
    for typed in ["restart", "restart-servers", "restartServers"] {
        assert_eq!(oc(&["universe", typed]).unwrap(), done);
        let asked = web.asked();
        assert_eq!(asked.len(), 1);
        assert!(asked[0].line().starts_with("POST apis.roblox.com/"));
        assert!(asked[0].address.ends_with("/universes/10:restartServers"));
    }
    let unknown = refused(keyless(&["universe", "explode"]));
    assert!(unknown.starts_with("Unknown universe action 'explode'. Available: get, "));
    let no_universe = refused(keyless(&["universe", "restart", "--key-env", KEY_ENV]));
    assert!(no_universe.contains("--universe"), "{no_universe}");
    assert!(web.asked().is_empty(), "something was sent for it");
}

#[test]
fn a_refused_key_is_told_and_nobody_else_is_tried() {
    if !alone("a_refused_key_is_told_and_nobody_else_is_tried") {
        return;
    }
    let web = Web::saying(|_| {
        let body = json!({ "code": "PERMISSION_DENIED", "message": "The key lacks scope x" });
        Some((403, body).into())
    });
    let told = refused(oc(&["data", "stores"]));
    for part in ["HTTP 403", "The key lacks scope x"] {
        assert!(told.contains(part), "{told}");
    }
    assert!(!told.contains("the-key"), "{told}");
    let asked = web.asked();
    assert_eq!(asked.len(), 1);
    assert_eq!(key_of(&asked[0]), Some("the-key"));
    let told = refused(oc(&["data", "stores", "--anonymous"]));
    assert!(told.contains("HTTP 403"), "{told}");
    assert_eq!(key_of(&web.asked()[0]), None);
}

#[test]
fn several_entries_are_read_and_counted_in_one_call() {
    if !alone("several_entries_are_read_and_counted_in_one_call") {
        return;
    }
    let web = web([
        (
            "/entries/p1",
            json!({ "value": { "coins": 5, "wins": { "a|x": 1, "a|y": 2 } } }),
        ),
        (
            "/entries/p2",
            json!({ "value": { "coins": 7, "wins": { "b|x": 4 } } }),
        ),
    ]);
    let read = |more: &[&str]| oc(&[&["data", "get", "Players", "p{1..3}"][..], more].concat());
    let all = read(&[]).unwrap();
    assert_eq!((&all["requested"], &all["found"]), (&json!(3), &json!(2)));
    assert_eq!(all["missing"], json!(["p3"]));
    assert_eq!(all["entries"]["p1"]["value"]["coins"], 5);
    let asked = web.lines();
    assert_eq!(asked.len(), 3);
    let first = "GET apis.roblox.com/cloud/v2/universes/10/data-stores/Players/entries/p1";
    assert!(asked.contains(&first.to_string()), "{asked:?}");
    let some = read(&["--select", "coins"]).unwrap();
    assert_eq!(
        some["entries"],
        json!({ "p1": { "coins": 5 }, "p2": { "coins": 7 } })
    );
    let sums = read(&["--sum", "coins,wins", "--group-by", "1"]).unwrap();
    assert_eq!(
        sums["sums"],
        json!({ "coins": 12.0, "wins.a": 3.0, "wins.b": 4.0 })
    );
    let raw = read(&["--sum", "coins", "--raw"]).unwrap();
    assert_eq!(raw["entries"]["p2"]["value"]["coins"], 7);
}

#[test]
fn all_goes_through_empty_pages_to_the_last() {
    if !alone("all_goes_through_empty_pages_to_the_last") {
        return;
    }
    let web = in_turn([
        json!({ "dataStores": [{ "id": "A" }], "nextPageToken": "1" }).into(),
        json!({ "nextPageToken": "2" }).into(),
        json!({ "dataStores": [{ "id": "B" }] }).into(),
    ]);
    let all = oc(&["data", "stores", "--all"]).unwrap();
    assert_eq!(all["dataStores"], json!([{ "id": "A" }, { "id": "B" }]));
    let asked = web.lines();
    assert_eq!(asked.len(), 3);
    assert!(asked[1].contains("pageToken=1") && asked[2].contains("pageToken=2"));
}

#[test]
fn a_wait_that_runs_out_gives_what_there_is_and_how_to_go_on() {
    if !alone("a_wait_that_runs_out_gives_what_there_is_and_how_to_go_on") {
        return;
    }
    let pending = json!({ "path": "operations/abc", "done": false });
    let picture = written("a.png", PNG);
    let wait = |seconds: &str| {
        let words = ["asset", "create", "Image", "Name", "Text", &picture];
        oc(&[&words[..], &["--wait", "--wait-timeout", seconds]].concat())
    };
    let web = Web::saying(move |_| Some(pending.clone().into()));
    let left = wait("0.1").unwrap();
    assert_eq!(left["done"], false);
    assert_eq!(left["next"], "rbx oc asset operation abc --wait");
    assert!(left["waited"].as_str().unwrap().starts_with("not finished"));
    drop(web);
    let web = in_turn([
        json!({ "path": "operations/abc", "done": false }).into(),
        json!({ "path": "operations/abc", "done": true, "response": { "assetId": "9" } }).into(),
    ]);
    let done = wait("30").unwrap();
    assert_eq!(done["response"]["assetId"], "9");
    let asked = web.lines();
    assert_eq!(asked[1], "GET apis.roblox.com/assets/v1/operations/abc");
}

/// The smallest picture there is.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89\0\0\0\rIDATx\x9cc\xf8\xcf\xc0\xf0\x1f\0\x05\0\x01\xff\x89\x99=\x1d\0\0\0\0IEND\xaeB`\x82";

#[test]
fn forms_files_and_raw_bodies_arrive_as_they_were_given() {
    if !alone("forms_files_and_raw_bodies_arrive_as_they_were_given") {
        return;
    }
    let root = temp_dir("bodies");
    let [one, two] = ["one.txt", "two.txt"].map(|name| written(name, name.as_bytes()));
    let object = written("body.json", br#"{"n":1}"#);
    let web = Web::saying(|_| Some(b"\x00\x01binary".as_slice().into()));
    let sent = |words: &[&str]| {
        let answer = oc(&[&["request"][..], words].concat());
        answer.unwrap_or_else(|error| panic!("{words:?}: {error:#}"));
        web.asked().remove(0)
    };
    let asked = sent(&[
        "post", "/v1/a", "--json", &object, "-q", "x=a b", "-q", "x=c", "--header", "X-Mine=1",
    ]);
    assert_eq!(asked.line(), "POST apis.roblox.com/v1/a?x=a+b&x=c");
    assert_eq!(asked.json(), json!({ "n": 1 }));
    assert_eq!(asked.header("x-mine"), Some("1"));
    let asked = sent(&["patch", "/v1/a", "--field", "a=1", "--field", "b=two"]);
    assert_eq!(asked.json(), json!({ "a": 1, "b": "two" }));
    let asked = sent(&["post", "/v1/a", "--url-field", "a=1 2"]);
    assert_eq!(asked.text(), "a=1+2");
    assert_eq!(
        asked.header("content-type"),
        Some("application/x-www-form-urlencoded")
    );
    let files = format!("files=[{},{}]", json!(one), json!(two));
    let asked = sent(&["post", "/v1/a", "--form", "name=Example", "--file", &files]);
    let arrived = asked.parts();
    assert_eq!(arrived[0], ["name", "", "", "Example"].map(str::to_string));
    assert_eq!(
        arrived[1],
        ["files", "one.txt", "application/octet-stream", "one.txt"].map(str::to_string)
    );
    assert_eq!(
        arrived[2],
        ["files", "two.txt", "application/octet-stream", "two.txt"].map(str::to_string)
    );
    let asked = sent(&[
        "put",
        "/v1/a",
        "--body-file",
        &one,
        "--content-type",
        "text/plain",
    ]);
    assert_eq!(asked.text(), "one.txt");
    assert_eq!(asked.header("content-type"), Some("text/plain"));
    let saved = root.join("answer.bin");
    sent(&["get", "/v1/a", "-o", saved.to_str().unwrap()]);
    assert_eq!(std::fs::read(saved).unwrap(), b"\x00\x01binary");
    let asked = sent(&["get", "/v1/a", "--oauth-env", KEY_ENV]);
    assert_eq!(asked.header("authorization"), Some("Bearer the-key"));
    assert_eq!(key_of(&asked), None);
}

#[test]
fn an_asset_goes_back_to_a_version_by_its_form() {
    if !alone("an_asset_goes_back_to_a_version_by_its_form") {
        return;
    }
    let web = web([("", json!({ "path": "assets/99/versions/3" }))]);
    oc(&["asset", "rollback", "99", "3"]).unwrap();
    let asked = web.asked().remove(0);
    assert_eq!(
        asked.line(),
        "POST apis.roblox.com/assets/v1/assets/99/versions:rollback"
    );
    let expected = ["assetVersion", "", "", "assets/99/versions/3"].map(str::to_string);
    assert_eq!(asked.parts(), [expected]);
}

#[test]
fn every_picture_of_an_upload_is_tried_and_told() {
    if !alone("every_picture_of_an_upload_is_tried_and_told") {
        return;
    }
    let [good, bad, other] = ["good.png", "bad.png", "other.png"].map(|name| written(name, PNG));
    let web = Web::saying(|asked| {
        let said = match asked.text().contains("Art 2") {
            true => (400, json!({ "message": "moderated" })),
            false => (
                200,
                json!({ "done": true, "response": { "assetId": "77" } }),
            ),
        };
        Some(said.into())
    });
    let words = ["image-upload", "--group", "5", "--name", "Art"];
    let told = refused(oc(&[&words[..], &[&good, &bad, &other]].concat()));
    for part in [
        "1 of 3 images refused (2 uploaded)",
        "Image 2 (",
        "moderated",
    ] {
        assert!(told.contains(part), "{told}");
    }
    let asked = web.asked();
    assert_eq!(asked.len(), 3);
    let sent = asked[0].parts();
    let request: Value = serde_json::from_str(&sent[0][3]).unwrap();
    assert_eq!(request["displayName"], "Art 1");
    assert_eq!(
        request["creationContext"]["creator"],
        json!({ "groupId": "5" })
    );
    std::fs::write(&bad, "no picture").unwrap();
    let told = refused(oc(&[&words[..], &[&good, &bad]].concat()));
    assert!(told.contains("bad.png"), "{told}");
    assert!(
        web.asked().is_empty(),
        "one went up before all were checked"
    );
    let one = oc(&["image-upload", "--user", "7", &good]).unwrap();
    assert_eq!(one["images"][0]["uri"], "rbxassetid://77");
}

#[test]
fn an_upload_roblox_still_works_on_is_followed_to_its_end() {
    if !alone("an_upload_roblox_still_works_on_is_followed_to_its_end") {
        return;
    }
    let file = written("slow.png", PNG);
    let working = || json!({ "path": "operations/op", "done": false }).into();
    let web = in_turn([
        working(),
        working(),
        json!({ "done": true, "response": { "assetId": "88" } }).into(),
        working(),
        json!({ "done": true, "error": { "message": "too rude" } }).into(),
        working(),
        working(),
    ]);
    let upload = |seconds: &str| {
        let words = ["image-upload", "--user", "7", "--wait-seconds", seconds];
        oc(&[&words[..], &[&file]].concat())
    };
    let made = upload("30").unwrap();
    assert_eq!(made["images"][0]["uri"], "rbxassetid://88");
    let asked = web.lines();
    assert_eq!(
        asked[1..],
        ["GET apis.roblox.com/assets/v1/operations/op"; 2]
    );
    let told = refused(upload("30"));
    assert!(
        told.contains("rejected the image") && told.contains("too rude"),
        "{told}"
    );
    let left = upload("0").unwrap();
    assert_eq!(
        left["images"][0]["next"],
        "rbx oc asset operation op --wait"
    );
}

/// What `rbx` with these words prints in the project `root`.
fn rbx(root: &std::path::Path, words: &[&str]) -> Value {
    use crate::app::output::{CaptureMode, capture_output};
    use crate::cli::Commands;
    let typed = crate::cli::Cli::try_parse_from([&["rbx"][..], words].concat()).unwrap();
    let run = || match typed.command {
        Commands::ImageUpload(args) => crate::automation::commands::image_upload(args, Some(root)),
        Commands::AssetSearch(args) => crate::automation::tools::asset_search_command(args),
        Commands::Docs(args) => crate::project::workflows::run_docs(args),
        Commands::RojoUpload(args) => crate::cli::rojo::upload(args, Some(root)),
        _ => unreachable!(),
    };
    let (ended, printed, _) = capture_output(CaptureMode::Structured, run);
    ended.unwrap_or_else(|error| panic!("{words:?}: {error:#}"));
    printed.unwrap()
}

#[test]
fn files_of_a_manifest_go_up_once_and_are_compared_with_what_roblox_has() {
    if !alone("files_of_a_manifest_go_up_once_and_are_compared_with_what_roblox_has") {
        return;
    }
    let root = crate::tests::support::project_dir("manifest");
    for name in ["coin.png", "gem.png"] {
        std::fs::write(root.join(name), PNG).unwrap();
    }
    let files =
        json!([{ "source": "coin.png", "userId": 7 }, { "source": "gem.png", "userId": 7 }]);
    std::fs::write(root.join("art.json"), files.to_string()).unwrap();
    let web = Web::saying(|asked| {
        let about = |name: &str| {
            json!({
                "assetId": "1", "assetType": "Image", "displayName": name,
                "creationContext": { "creator": { "userId": "7" } },
                "moderationResult": { "moderationState": "Approved" },
            })
        };
        let said = match asked.address.strip_prefix("apis.roblox.com/assets/v1/")? {
            "assets" if asked.text().contains(r#""displayName":"coin""#) => {
                json!({ "path": "operations/op" })
            }
            "assets" => json!({ "assetId": 99 }),
            "operations/op" => json!({ "done": true, "response": { "assetId": "77" } }),
            "assets/77" => about("coin"),
            "assets/99" => about("stone"),
            _ => return None,
        };
        Some(said.into())
    });
    let upload = |more: &[&str]| {
        let words = ["iu", "--manifest", "art.json", "--key-env", KEY_ENV];
        rbx(&root, &[&words[..], more].concat())
    };
    let made = upload(&[]);
    let ids = json!({ "coin.png": { "assetId": "77" }, "gem.png": { "assetId": "99" } });
    assert_eq!(made["assets"], ids, "{made}");
    assert_eq!(web.asked().len(), 3);
    assert_eq!(upload(&[])["assets"], ids);
    assert!(web.asked().is_empty(), "a finished file went up again");
    let compared = upload(&["--verify"]);
    let compared = ["coin.png", "gem.png"].map(|name| {
        let found = &compared["assets"][name]["verification"];
        (found["ok"].clone(), found["nameMatches"].clone())
    });
    let expected = [(json!(true), json!(true)), (json!(false), json!(false))];
    assert_eq!(compared, expected);
    assert!(web.asked().iter().all(|asked| asked.method == "GET"));
    let batch = json!({
        "files": [{ "source": "coin.png" }], "journal": root.join("other.json"),
        "verify": false, "details": false,
    });
    let asked = json!({ "images": [], "batch": batch, "keyEnv": KEY_ENV });
    let refused = super::assets::upload(&root, &asked, None).unwrap_err();
    assert!(
        refused.0.m.contains("No Studio is open to say who"),
        "{}",
        refused.0.m
    );
}

#[test]
fn only_a_published_version_is_looked_for_in_what_players_get() {
    if !alone("only_a_published_version_is_looked_for_in_what_players_get") {
        return;
    }
    let file = temp_dir("sent-version").join("place.rbxlx");
    std::fs::write(&file, r#"<roblox version="4"></roblox>"#).unwrap();
    let file = file.to_str().unwrap();
    let web = Web::saying(|asked| {
        let sends = asked.method == "POST";
        Some(match sends {
            true => json!({ "versionNumber": 5 }).into(),
            false => (403, json!({})).into(),
        })
    });
    let saved = oc(&["place", "publish", file, "-q", "versionType=Saved"]).unwrap();
    assert_eq!(saved, json!({ "versionNumber": 5 }));
    assert_eq!(web.asked().len(), 1);
    let published = oc(&["place", "publish", file]).unwrap();
    assert!(published.get("live").is_some(), "{published}");
    let asked = web.asked();
    assert!(asked.len() > 1 && asked[1].method == "GET", "{published}");
}

#[test]
fn a_rojo_project_goes_up_to_its_place_the_way_its_key_may() {
    if !alone("a_rojo_project_goes_up_to_its_place_the_way_its_key_may") {
        return;
    }
    let root = crate::tests::support::project_dir("rojo-upload");
    let scripts = root.join("src/ServerScriptService");
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::write(scripts.join("Main.server.luau"), "print(1)").unwrap();
    let web = Web::saying(|asked| {
        let old_key = asked.header("x-api-key") == Some("old");
        let said = match asked.address.strip_prefix("apis.roblox.com/")? {
            "assets/v1/assets/20" if old_key => return Some((403, json!({})).into()),
            "assets/v1/assets/20" => json!({ "path": "operations/op" }),
            "assets/v1/operations/op" => json!({ "done": true, "response": { "revisionId": "4" } }),
            "universes/v1/10/places/20/versions?versionType=Published" => {
                json!({ "versionNumber": 5 })
            }
            _ => return None,
        };
        Some(said.into())
    });
    let upload = |key: &str| {
        let words = ["rojo", "upload", "--asset_id", "20", "--universe_id", "10"];
        rbx(&root, &[&words[1..], &["--api_key", key]].concat())
    };
    let sent = upload("new");
    assert_eq!(
        (&sent["done"], &sent["revision"]),
        (&json!(true), &json!("4"))
    );
    let asked = web.asked();
    assert_eq!(asked[0].line(), "PATCH apis.roblox.com/assets/v1/assets/20");
    let parts = asked[0].parts();
    let request: Value = serde_json::from_str(&parts[0][3]).unwrap();
    assert_eq!(request, json!({ "assetId": "20", "published": true }));
    assert!(parts[1][3].starts_with("<roblox!"), "no place was sent");
    upload("old");
    let asked = web.asked();
    let sent = |asked: &&crate::tests::web::Asked| asked.method == "POST";
    let asked = asked.iter().find(sent).expect("nothing was published");
    assert_eq!(key_of(asked), Some("old"));
    assert!(asked.text().starts_with("<roblox!"), "no place was sent");
}

#[test]
fn assets_are_shown_side_by_side_and_those_without_a_picture_are_named() {
    if !alone("assets_are_shown_side_by_side_and_those_without_a_picture_are_named") {
        return;
    }
    let mut is_drawn = false;
    let web = Web::saying(move |asked| {
        if asked.address == "pictures.rbxcdn.com/911" {
            return Some(PNG.into());
        }
        let first = match std::mem::replace(&mut is_drawn, true) {
            true => "Completed",
            false => "Pending",
        };
        let pictures = json!({ "data": [
            { "targetId": 911, "state": first, "imageUrl": "https://pictures.rbxcdn.com/911" },
            { "targetId": 904, "state": "Blocked" },
        ] });
        let asks = asked
            .address
            .starts_with("thumbnails.roblox.com/v1/assets?assetIds=911,904&");
        asks.then(|| pictures.into())
    });
    let root = temp_dir("pictures");
    let shot = root.join("shown.png");
    let told = rbx(
        &root,
        &["as", "901", "904", "--shot", shot.to_str().unwrap()],
    );
    assert_eq!(told["noPicture"], json!([904]), "{told}");
    assert_eq!(web.asked().len(), 3, "a picture still drawn is waited for");
    assert!(std::fs::read(shot).unwrap().starts_with(&PNG[..8]));
}

#[test]
fn the_documentation_is_loaded_once_a_day_and_refused_without_pages() {
    if !alone("the_documentation_is_loaded_once_a_day_and_refused_without_pages") {
        return;
    }
    let page = "<document url=\"/docs/en-us/reference/engine/classes/Folder.md\" title=\"Folder\">\r\n---\r\nname: Folder\r\ntype: class\r\nsummary: \"Holds things.\"\r\n---\r\n\r\n</document>\r\n";
    let web = Web::saying(move |asked| {
        let text = match asked.address.as_str() {
            "create.roblox.com/docs/reference/engine/llms.txt" => "- [Folder](/docs)\r\n",
            "create.roblox.com/docs/llms-full.txt" => page,
            _ => return None,
        };
        Some(text.as_bytes().into())
    });
    let root = temp_dir("docs");
    for asked in [2, 0] {
        let told = rbx(&root, &["docs", "Folder"]);
        let text = told["text"].as_str().unwrap();
        assert!(text.contains("Holds things."), "{text}");
        assert_eq!(web.asked().len(), asked);
    }
    drop(web);
    std::fs::remove_dir_all(crate::app::update::user_data_dir().unwrap().join("cache")).unwrap();
    let _web = Web::saying(|_| Some(b"We are down".as_slice().into()));
    let told = format!("{:#}", super::docs::library().unwrap_err());
    assert!(told.contains("sent no documentation pages"), "{told}");
}

#[test]
fn another_stored_key_is_named_where_the_one_used_is_refused() {
    if !alone("another_stored_key_is_named_where_the_one_used_is_refused") {
        return;
    }
    if cfg!(target_os = "macos") {
        return; // Its keychain belongs to whoever is signed in.
    }
    for name in ["first", "team"] {
        super::keys::add(name, &format!("{name}-secret")).unwrap();
    }
    let good = written("a.png", PNG);
    let web = Web::saying(|_| Some((403, json!({ "message": "no" })).into()));
    let words = ["image-upload", "--user", "7", &good];
    let told = refused(keyless(&words));
    assert!(told.contains("(available: team)"), "{told}");
    assert_eq!(key_of(&web.asked()[0]), Some("first-secret"));
    let told = refused(keyless(&[&words[..], &["--key", "team"]].concat()));
    assert!(told.contains("(available: first)"), "{told}");
    assert_eq!(key_of(&web.asked()[0]), Some("team-secret"));
    assert!(!told.contains("-secret"), "{told}");
}

#[test]
fn the_index_of_operations_and_the_help_of_each() {
    let all = keyless(&["routes"]).unwrap();
    for (category, count) in all.as_object().unwrap() {
        let help = super::routes::category_help(category);
        let operations = keyless(&["routes", category]).unwrap();
        let operations = operations[category].as_array().unwrap();
        assert_eq!(operations.len() as u64, count.as_u64().unwrap());
        for operation in operations {
            let operation = operation.as_str().unwrap();
            assert!(
                help.contains(operation),
                "{category} --help has no {operation}"
            );
        }
    }
    let data = super::routes::category_help("data");
    let line = |action: &str| {
        let mut lines = data.lines().map(str::trim_start);
        let line = lines.find(|line| line.starts_with(action));
        line.unwrap_or_else(|| panic!("{data}")).to_string()
    };
    assert!(
        line("delete-store").contains("DELETE"),
        "{}",
        line("delete-store")
    );
    assert!(data.contains("Aliases: "));
}

#[test]
fn a_key_goes_where_roblox_reads_it_and_nowhere_else() {
    if !alone("a_key_goes_where_roblox_reads_it_and_nowhere_else") {
        return;
    }
    let web = web([("", json!({ "targetId": 1 }))]);
    let keyed = |words: &[&str]| {
        oc(words).unwrap();
        let [asked] = &web.asked()[..] else {
            panic!("{words:?}")
        };
        (asked.line(), key_of(asked).is_some())
    };
    for (words, page) in [
        (["asset", "thumbnail-3d"], "assets-thumbnail-3d?assetId=7"),
        (["avatar", "avatar-3d"], "users/avatar-3d?userId=7"),
        (["avatar", "outfit-3d"], "users/outfit-3d?outfitId=7"),
    ] {
        let line = format!("GET thumbnails.roblox.com/v1/{page}");
        assert_eq!(keyed(&[&words[..], &["7"]].concat()), (line, true));
    }
    for (address, key) in [
        ("https://apis.roblox.com/cloud/v2/users/1", true),
        ("https://thumbnails.roblox.com/v1/assets?assetIds=7", false),
        ("https://games.roblox.com/v1/games-3d", false),
    ] {
        let line = address.replace("https://", "GET ");
        assert_eq!(keyed(&["request", "get", address]), (line, key));
    }
}

const SERVERS: &str = "apis.roblox.com/server-management/v1/universes/10/places/20/versions";

/// Two servers of version 9 and one of version 8 run; one of version 7 ended.
fn servers_of_a_game(asked: &Asked) -> Option<Answer> {
    let address = asked.address.strip_prefix(SERVERS)?;
    let (path, query) = address.split_once('?').unwrap_or((address, ""));
    let server = |job: &str, version: u64, players: u64| {
        json!({
            "jobId": job, "placeVersion": version.to_string(), "occupancy": players,
            "maxOccupancy": 20, "uptime": "01:02:03.4567", "type": "Standard",
        })
    };
    let log = |severity: u64, message: &str| json!({ "severity": severity, "message": message, "stackTrace": "Shop:3", "placeVersion": "7" });
    let running = [server("aa", 9, 3), server("bb", 9, 12), server("cc", 8, 1)];
    Some(match path {
        "/-/game-servers" if query.contains("jobId") => {
            let named = running.iter().find(|one| {
                let job = one["jobId"].as_str().unwrap();
                query.contains(&format!("%22{job}%22"))
            });
            json!({ "gameServers": named.into_iter().collect::<Vec<_>>() }).into()
        }
        "/-/game-servers" => json!({ "gameServers": running, "totalCount": 3 }).into(),
        "/7/game-servers" => json!({ "gameServers": [server("dd", 7, 0)] }).into(),
        "/-/game-servers/dd/logs" => json!({ "gameServerLogs": [log(1, "ended")] }).into(),
        "/9/game-servers/aa/logs" => {
            json!({ "gameServerLogs": [log(3, "Sold out"), log(0, "hello"), log(3, "Sold out")] })
                .into()
        }
        "/8/game-servers/cc/logs" => json!({ "gameServerLogs": [log(3, "Sold out")] }).into(),
        _ => return None,
    })
}

#[test]
fn the_running_servers_of_a_place_are_told_by_version_and_found_by_job() {
    if !alone("the_running_servers_of_a_place_are_told_by_version_and_found_by_job") {
        return;
    }
    let web = Web::saying(servers_of_a_game);
    let listed = oc(&["server", "list"]).unwrap();
    assert_eq!(
        [&listed["servers"], &listed["players"], &listed["placeId"]],
        [&json!(3), &json!(16), &json!(20)]
    );
    let newest = &listed["versions"][0];
    assert_eq!(
        [&newest["version"], &newest["players"]],
        [&json!(9), &json!(15)]
    );
    let fullest = json!({
        "jobId": "bb", "players": 12, "maxPlayers": 20, "type": "Standard", "uptime": "01:02:03"
    });
    assert_eq!(newest["servers"][0], fullest);
    web.asked();

    let found = oc(&["server", "find", " AA "]).unwrap();
    assert_eq!(
        [&found["version"], &found["server"]["jobId"]],
        [&json!("9"), &json!("aa")]
    );
    let ended = oc(&["server", "find", "dd"]).unwrap();
    assert_eq!(ended["version"], "7", "its logs name its version");
    let told = refused(oc(&["server", "find", "dd", "--active"]));
    assert!(
        told.contains("No running server with job dd in place 20"),
        "{told}"
    );
}

#[test]
fn the_logs_of_all_servers_are_grouped_and_a_gone_server_is_named() {
    if !alone("the_logs_of_all_servers_are_grouped_and_a_gone_server_is_named") {
        return;
    }
    let _web = Web::saying(servers_of_a_game);
    let all = oc(&["server", "logs", "--severity", "error", "--grep", "SOLD"]).unwrap();
    assert_eq!(all["versions"], json!([9, 8]));
    assert_eq!([&all["found"], &all["read"]], [&json!(3), &json!(2)]);
    assert!(all["unavailable"]["bb"].is_string(), "{all}");
    let groups = all["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1, "{all}");
    let sold = &groups[0];
    assert_eq!(
        [&sold["count"], &sold["affectedJobs"], &sold["versions"]],
        [&json!(3), &json!(2), &json!([9, 8])]
    );
    assert_eq!(sold["example"]["severityName"], "error");

    let one = oc(&["server", "logs", "9", "aa", "--severity", "output"]).unwrap();
    assert_eq!(one["fetched"], 3, "{one}");
    assert_eq!(one["gameServerLogs"][0]["message"], "hello");
    let told = refused(oc(&["server", "logs", "9", "bb", "--severity", "loud"]));
    assert!(told.contains("Unknown severity 'loud'"), "{told}");
}

#[test]
fn a_move_to_the_newest_version_is_previewed_followed_and_reported() {
    use std::sync::{Arc, Mutex};
    if !alone("a_move_to_the_newest_version_is_previewed_followed_and_reported") {
        return;
    }
    let old = Arc::new(Mutex::new(0u64));
    let left = Arc::clone(&old);
    let web = Web::saying(move |asked| {
        let line = asked.line();
        let mut left = left.lock().unwrap();
        if line.ends_with("/v1/universes/10/restarts:forecast") {
            let now = *left;
            *left = left.saturating_sub(1);
            return Some(
                json!({ "placeForecasts": { "20": {
                    "instancesImpacted": now, "playersImpacted": 2 * now, "latestPlaceVersion": 9
                } } })
                .into(),
            );
        }
        if line.ends_with("GET apis.roblox.com/server-management/v1/universes/10/restarts") {
            return Some(json!({ "restartStatuses": {} }).into());
        }
        line.ends_with(":restartServers").then(|| json!({}).into())
    });
    let moved = |left: u64, more: &[&str]| {
        *old.lock().unwrap() = left;
        oc(&[&["universe", "migrate", "20"], more].concat())
    };
    let started = |web: &Web| {
        let asked = web.asked().into_iter();
        asked
            .filter(|asked| asked.method == "POST")
            .collect::<Vec<_>>()
    };

    let preview = moved(3, &["--preview"]).unwrap();
    let remaining = &preview["remaining"]["20"];
    assert_eq!(
        [
            &preview["started"],
            &remaining["servers"],
            &remaining["players"]
        ],
        [&json!(false), &json!(3), &json!(6)]
    );
    assert_eq!(moved(0, &[]).unwrap()["complete"], true, "nothing is old");
    assert!(started(&web).is_empty());

    let done = moved(1, &["--wait"]).unwrap();
    assert_eq!(
        [&done["started"], &done["complete"], &done["failedVersions"]],
        [&json!(true), &json!(true), &json!([])]
    );
    let sent = started(&web);
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].json(),
        json!({ "placeIds": [20], "closeAllVersions": false, "bleedOffServers": false })
    );
}

#[test]
fn a_product_is_made_and_changed_by_options_and_shown_as_it_stands_then() {
    if !alone("a_product_is_made_and_changed_by_options_and_shown_as_it_stands_then") {
        return;
    }
    let icon = written("icon.png", PNG);
    let web = Web::saying(|asked| {
        let made = json!({ "productId": 5 });
        let shown = json!({ "productId": 5, "name": "Coins" });
        Some(if asked.method == "GET" { shown } else { made }.into())
    });
    let form = |asked: &Asked| {
        let fields = asked.parts().into_iter().map(|[name, file, _, content]| {
            let value = if file.is_empty() { content } else { file };
            format!("{name}={value}")
        });
        let mut fields = fields.collect::<Vec<_>>();
        fields.sort();
        fields.join(" ")
    };
    let all = "apis.roblox.com/developer-products/v2/universes/10/developer-products";
    let words = ["product", "create", "Coins", "--price", "50", "--for-sale"];
    let made = oc(&[&words[..], &["--image", &icon]].concat()).unwrap();
    assert_eq!(made["created"], true);
    assert_eq!(made["product"]["name"], "Coins", "{made}");
    let asked = web.asked();
    assert_eq!(asked[0].line(), format!("POST {all}"));
    assert_eq!(
        form(&asked[0]),
        "imageFile=icon.png isForSale=true name=Coins price=50"
    );
    assert_eq!(asked[1].line(), format!("GET {all}/5/creator"));
    let words = ["product", "update", "5", "--name", "Gems", "--description"];
    let more = [
        "Shiny",
        "--for-sale=false",
        "--regional-pricing",
        "--managed-pricing=false",
        "--store-page",
    ];
    let changed = oc(&[&words[..], &more].concat()).unwrap();
    assert_eq!(changed["updated"], true);
    let asked = web.asked();
    assert_eq!(asked[0].line(), format!("PATCH {all}/5"));
    assert_eq!(
        form(&asked[0]),
        "description=Shiny isForSale=false isManagedPricingEnabled=false isRegionalPricingEnabled=true name=Gems storePageEnabled=true"
    );
    let told = refused(oc(&["product", "update", "5"]));
    assert!(told.contains("Name what to change"), "{told}");
    let told = refused(oc(&["product", "get", "5", "--price", "4"]));
    assert!(told.contains("--price"), "{told}");
    assert!(web.asked().is_empty());
}
