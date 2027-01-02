//! What the commands for a running test ask its windows and make of the answers.
use std::collections::BTreeMap;
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Mutex};

use clap::Parser;

use super::play_state_tests::answering;
use super::*;
use crate::app::output::{CaptureMode, capture_output};
use crate::studio::bridge::routing_tests::{edit_info, fixture, play_info};
use crate::tests::support::{project_dir, runs_in_its_own_process, temp_dir, told};

/// The windows of a running test, and the process that stands for the Studio of
/// its Edit window.
struct Windows(BTreeMap<&'static str, TcpStream>, std::process::Child);

impl Drop for Windows {
    fn drop(&mut self) {
        let _ = self.1.kill();
        let _ = self.1.wait();
    }
}

/// The Edit window, the server and the client "Ann" of a test that runs in
/// windows of its own, which answer as `answer(runtime, method, params)`.
fn running_test(
    answer: impl Fn(&str, &str, &Value) -> Value + Clone + Send + 'static,
) -> (BridgeServer, Windows) {
    let bridge = fixture();
    let studio = crate::tests::support::sleeper();
    let (edit, test) = (studio.id(), std::process::id());
    let windows = [
        (edit, "edit", edit_info("edit", 20)),
        (
            test,
            "server",
            play_info("server", "edit", BRIDGE_ROLE_PLAY_SERVER, "", 20),
        ),
        (
            test,
            "client",
            play_info("client", "edit", BRIDGE_ROLE_PLAY_CLIENT, "Ann", 20),
        ),
    ];
    let windows = windows.map(|(pid, runtime, info)| {
        let answer = answer.clone();
        let window = answering(pid, &bridge, info, move |method, params| {
            answer(runtime, method, params)
        });
        (runtime, window)
    });
    (bridge, Windows(windows.into(), studio))
}

type Asked = Arc<Mutex<Vec<Value>>>;

fn asked_since(asked: &Asked) -> Vec<Value> {
    std::mem::take(&mut *asked.lock().unwrap())
}

// On the Mac input needs a Studio window, which its shield covers.
#[cfg(not(target_os = "macos"))]
#[test]
fn a_press_waits_for_a_late_button_and_tells_what_it_hit() {
    let asked = Asked::default();
    let seen = Arc::clone(&asked);
    let (bridge, _windows) = running_test(move |runtime, method, params| match method {
        "getGuiBounds" => {
            assert_eq!(runtime, "client");
            let mut seen = seen.lock().unwrap();
            seen.push(params["path"].clone());
            match params["path"].as_str() {
                Some("Shop.Buy") if seen.len() == 1 => {
                    json!({ "ok": false, "error": "Path segment 'Shop' matched nothing under PlayerGui" })
                }
                Some("Shop.Sold") => {
                    json!({ "ok": true, "refusal": "Shop.Sold is disabled", "clickable": ["Shop.Buy", "Shop.Close"] })
                }
                path => json!({
                    "ok": true, "fullName": path, "ordinalPath": path, "id": "7", "matchedCount": 1,
                    "x": 40.5, "y": 60, "viewportWidth": 800, "viewportHeight": 600,
                }),
            }
        }
        "sendVirtualInput" => {
            seen.lock().unwrap().push(params["actions"].clone());
            json!({ "ok": true, "hits": [{ "note": "A.Glass is over it" }], "throughSystemUi": "TopBar" })
        }
        _ => json!({ "ok": true }),
    });
    let press = |words: &str| {
        let words = ["press"].into_iter().chain(words.split(' '));
        press_result(&PressArgs::try_parse_from(words).unwrap(), &bridge)
    };
    let done = press("Shop.Buy --right --hold 90").unwrap();
    assert_eq!(
        done,
        json!({
            "ok": true, "action": "press", "target": "Shop.Buy", "ordinalPath": "Shop.Buy",
            "id": "7", "matchedCount": 1, "viewportX": 40.5, "viewportY": 60.0,
            "inputMethod": "virtual", "note": "A.Glass is over it", "throughSystemUi": "TopBar",
        })
    );
    let click = json!([{
        "type": "right-click", "button": "right", "path": "Shop.Buy", "id": null, "holdMs": 90, "rested": true,
    }]);
    assert_eq!(
        asked_since(&asked),
        [json!("Shop.Buy"), json!("Shop.Buy"), click]
    );

    press("Door --world").unwrap();
    assert_eq!(asked_since(&asked)[0], "Workspace.Door");

    let refused = press("Shop.Sold").unwrap_err().to_string();
    assert_eq!(
        refused,
        "Shop.Sold is disabled. Clickable now: Shop.Buy, Shop.Close"
    );
    assert_eq!(asked_since(&asked), ["Shop.Sold"], "nothing was pressed");
}

#[test]
fn input_waits_for_a_window_that_has_no_size_yet() {
    let asked = Asked::default();
    let seen = Arc::clone(&asked);
    let (bridge, _windows) = running_test(move |_, method, params| match method {
        "sendVirtualInput" => {
            let mut seen = seen.lock().unwrap();
            seen.push(params["actions"].clone());
            match seen.len() {
                1 | 2 => json!({ "ok": false, "withoutSize": true, "error": "no size yet" }),
                _ => json!({ "ok": true }),
            }
        }
        _ => json!({ "ok": true }),
    });
    let click = json!({ "type": "button", "button": "left", "down": true, "x": 4, "y": 5 });
    send_virtual_input(&bridge, None, vec![click.clone()]).unwrap();
    assert_eq!(asked_since(&asked), vec![json!([click]); 3]);
}

#[test]
fn a_window_that_never_gets_a_size_ends_the_wait_for_it() {
    let asked = Asked::default();
    let seen = Arc::clone(&asked);
    let (bridge, _windows) = running_test(move |_, method, _| match method {
        "sendVirtualInput" => {
            json!({ "ok": false, "withoutSize": true, "error": "no size yet" })
        }
        "getGuiInventory" => {
            seen.lock().unwrap().push(json!(method));
            json!({ "ok": true, "withoutSize": true, "nodes": [] })
        }
        _ => json!({ "ok": true }),
    });
    for (viewport, without) in [
        (None, false),
        (Some((1, 1)), true),
        (Some((800, 1)), true),
        (Some((1, 600)), true),
        (Some((2, 2)), false),
    ] {
        assert_eq!(without_size(viewport), without, "{viewport:?}");
    }
    let listed = ui_result(&UiArgs::try_parse_from(["ui"]).unwrap(), &bridge).unwrap();
    assert!(listed.get("withoutSize").is_none(), "{listed}");
    assert_eq!(asked_since(&asked).len(), 1);

    let click = json!({ "type": "button", "button": "left", "down": true, "x": 4, "y": 5 });
    let (end, ended) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let _windows = _windows;
        let refused = send_virtual_input(&bridge, None, vec![click]).unwrap_err();
        end.send(refused.to_string()).unwrap();
    });
    let refused = ended.recv_timeout(Duration::from_secs(40)).unwrap();
    assert_eq!(refused, "no size yet");
}

/// A refusal lets go of every key, so a click that is asked again would come
/// without the keys that were held for it.
#[test]
fn a_refused_click_is_not_asked_again_while_something_is_held() {
    let click = json!({ "type": "click", "path": "Row.Go", "step": 2, "holdMs": 1 });
    let asks = |first: Vec<Value>, answer: Value| {
        let asked = Asked::default();
        let seen = Arc::clone(&asked);
        let (bridge, _windows) = running_test(move |_, method, params| match method {
            "sendVirtualInput" if params["actions"][0]["type"] == "click" => {
                let mut seen = seen.lock().unwrap();
                seen.push(params["actions"].clone());
                match seen.len() {
                    1 => json!({
                        "ok": false, "failedStep": 2,
                        "error": "GUI element Row.Go is covered by Chat.Bar",
                    }),
                    _ => json!({ "ok": true }),
                }
            }
            "sendVirtualInput" => answer.clone(),
            _ => json!({ "ok": true }),
        });
        let actions = first.into_iter().chain([click.clone()]).collect();
        let done = send_virtual_input(&bridge, None, actions);
        (asked_since(&asked).len(), done.is_ok())
    };
    let wait = json!({ "type": "wait", "ms": MAX_VIRTUAL_CALL_WAIT_MS });
    let key = json!({ "type": "key", "key": "W", "down": true });
    let ok = json!({ "ok": true });
    assert_eq!(asks(vec![wait.clone()], ok.clone()), (2, true));
    assert_eq!(asks(vec![key, wait.clone()], ok), (1, false));
    for held in ["heldKeys", "heldButtons", "heldTouches"] {
        let earlier = json!({ "ok": true, held: ["W"] });
        assert_eq!(asks(vec![wait.clone()], earlier), (1, false), "{held}");
    }
}

#[test]
fn a_screen_that_just_got_its_size_has_time_to_lay_out() {
    let (bridge, _windows) = running_test(|_, _, _| json!({ "ok": true }));
    let asked = |refusals: &[&str]| {
        let count = std::cell::Cell::new(0);
        let bounds = once_laid_out(&bridge, || {
            let refusal = refusals.get(count.replace(count.get() + 1));
            Ok(json!({ "refusal": refusal }))
        });
        (count.get(), bounds.unwrap()["refusal"].take())
    };
    let covered = "GUI element Row.Go is covered by Chat.Bar";
    let began = Instant::now();
    assert_eq!(asked(&[covered, covered]), (3, Value::Null));
    assert!(began.elapsed() >= CLICK_TARGET_POLL * 2);
    assert_eq!(asked(&[]), (1, Value::Null));
    let disabled = "Row.Go is disabled";
    assert_eq!(asked(&[disabled]), (1, json!(disabled)));
    let (often, refusal) = asked(&[covered; 1000]);
    assert!(often > 2 && refusal == covered, "{often} {refusal}");
}

/// A test whose client answers `method` with each of `answers` and then with
/// the last of them, and has a screen of 1x1. Time passes there as it is asked
/// to. With what was asked of `method`.
fn without_a_size(method: &'static str, answers: Vec<Value>) -> (BridgeServer, Windows, Asked) {
    let asked = Asked::default();
    let seen = Arc::clone(&asked);
    let (bridge, windows) = running_test(move |_, called, params| match called {
        "getMouseLocation" => json!({ "ok": true, "viewportWidth": 1, "viewportHeight": 1 }),
        "passTime" => {
            let seconds = params["seconds"].as_f64().unwrap();
            json!({ "ok": true, "skippedMs": seconds * 1000.0 })
        }
        _ if called == method => {
            let mut seen = seen.lock().unwrap();
            seen.push(params.clone());
            assert!(seen.len() < 100, "{method} is asked again and again");
            answers[seen.len().min(answers.len()) - 1].clone()
        }
        _ => json!({ "ok": true }),
    });
    (bridge, windows, asked)
}

const SCREEN: Option<(i32, i32)> = Some((800, 600));
const NO_SCREEN: Option<(i32, i32)> = Some((1, 1));

#[test]
fn a_client_has_got_a_size_only_where_it_had_none() {
    for (size, expected) in [
        (None, false),
        (NO_SCREEN, true),
        (Some((1, 600)), true),
        (Some((800, 0)), true),
        (Some((2, 2)), false),
        (SCREEN, false),
    ] {
        assert_eq!(without_size(size), expected, "{size:?}");
    }
    let (bridge, _windows, _) = without_a_size("", Vec::new());
    for (recovered, expected) in [(SCREEN, true), (NO_SCREEN, false), (None, false)] {
        RECOVERED.set(Some(recovered));
        let gave = gave_client_a_size(&bridge, None).unwrap();
        assert_eq!(gave, expected, "{recovered:?}");
    }
    let (bridge, _windows) =
        running_test(|_, _, _| json!({ "ok": true, "viewportWidth": 800, "viewportHeight": 600 }));
    RECOVERED.set(Some(SCREEN));
    assert!(!gave_client_a_size(&bridge, None).unwrap());
}

/// What a click is told on its way, how often it is sent and how it ends.
#[test]
fn a_click_waits_for_what_a_new_screen_still_lays_out() {
    let refusal = |reason: &str, more: Value| {
        let error = format!("GUI element Shop.Buy {reason}");
        let mut answer = json!({ "ok": false, "failedStep": 1, "error": error });
        let more = more.as_object().unwrap().clone();
        answer.as_object_mut().unwrap().extend(more);
        answer
    };
    let covered = refusal("is covered by Chat.Bar", json!({}));
    let under_menu = refusal("is covered by Menu", json!({ "open": "Menu is open" }));
    let disabled = refusal("is disabled", json!({}));
    let no_size = refusal("is without a size", json!({ "withoutSize": true }));
    let late = refusal(
        "is without a size",
        json!({ "withoutSize": true, "skippedMs": 2_500 }),
    );
    let done = json!({ "ok": true });
    let click = json!({ "type": "click", "path": "Shop.Buy", "step": 1 });
    let key_down = json!({ "type": "key", "key": "W", "down": true });
    let long_wait = json!({ "type": "wait", "ms": MAX_VIRTUAL_CALL_WAIT_MS });
    let held_click = json!({ "type": "click", "path": "Shop.Buy", "step": 1, "holdMs": 1 });
    for (recovered, actions, answers, sent, is_ok) in [
        (None, vec![click.clone()], vec![&covered, &done], 2, true),
        (None, vec![click.clone()], vec![&disabled, &done], 1, false),
        (
            None,
            vec![click.clone()],
            vec![&under_menu, &done],
            1,
            false,
        ),
        // The one that closes a menu is for after the window has its size.
        (
            SCREEN,
            vec![click.clone()],
            vec![&no_size, &under_menu, &done],
            3,
            true,
        ),
        (
            NO_SCREEN,
            vec![click.clone()],
            vec![&no_size, &under_menu, &done],
            2,
            false,
        ),
        // A new screen gives the scripts the time of a new click.
        (
            SCREEN,
            vec![click.clone()],
            vec![&late, &covered, &done],
            3,
            true,
        ),
        // A refusal lets go of what an earlier call holds.
        (
            None,
            vec![key_down, long_wait, held_click],
            vec![&done, &covered, &done],
            2,
            false,
        ),
    ] {
        let case = format!("{recovered:?} {actions:?} {answers:?}");
        let answers = answers.into_iter().cloned().collect();
        let (bridge, _windows, asked) = without_a_size("sendVirtualInput", answers);
        RECOVERED.set(Some(recovered));
        let ended = play_virtual_input(&bridge, None, actions);
        assert_eq!(asked_since(&asked).len(), sent, "{case} {ended:?}");
        assert_eq!(ended.is_ok(), is_ok, "{case}");
    }

    // One that the client still holds from before is let go of as well.
    let held = json!({ "ok": true, "heldKeys": ["W"] });
    let second = refusal("is covered by Chat.Bar", json!({ "failedStep": 2 }));
    let (bridge, _windows, asked) = without_a_size("sendVirtualInput", vec![held, second, done]);
    let wait = json!({ "type": "wait", "ms": 1 });
    let click = json!({ "type": "click", "path": "Shop.Buy", "step": 2 });
    play_virtual_input(&bridge, None, vec![wait, click.clone()]).unwrap_err();
    assert_eq!(asked_since(&asked).len(), 2);

    // A window that never gets a size is given up after the time of a busy computer.
    let (bridge, _windows, asked) = without_a_size("sendVirtualInput", vec![no_size]);
    RECOVERED.set(Some(NO_SCREEN));
    play_virtual_input(&bridge, None, vec![click]).unwrap_err();
    let most = DRAWN_TARGET_WAIT / CLICK_TARGET_POLL.as_secs_f64();
    let sent = asked_since(&asked).len() as f64;
    assert!((most / 2.0..most + 3.0).contains(&sent), "{sent}");
}

#[cfg(not(target_os = "macos"))]
#[test]
fn a_press_reads_its_target_again_once_the_screen_has_a_size() {
    let at = |x: u32, size: i32| {
        json!({
            "ok": true, "fullName": "Shop.Buy", "x": x, "y": 5,
            "viewportWidth": size, "viewportHeight": size,
        })
    };
    let args = PressArgs::try_parse_from(["press", "Shop.Buy"]).unwrap();
    for (recovered, first, expected) in [
        (SCREEN, at(1, 1), 2),
        (NO_SCREEN, at(1, 1), 1),
        (SCREEN, at(1, 600), 1),
    ] {
        let (bridge, _windows, asked) = without_a_size("getGuiBounds", vec![first, at(2, 600)]);
        RECOVERED.set(Some(recovered));
        let pressed = press_result(&args, &bridge).unwrap();
        assert_eq!(pressed["viewportX"], f64::from(expected), "{recovered:?}");
        assert_eq!(asked_since(&asked).len(), expected as usize);
    }
    // What stays over it is told after the time of a click.
    let mut covered = at(1, 1);
    covered["refusal"] = json!("GUI element Shop.Buy is covered by Chat.Bar");
    let (bridge, _windows, asked) = without_a_size("getGuiBounds", vec![covered]);
    RECOVERED.set(Some(SCREEN));
    let refused = press_result(&args, &bridge).unwrap_err().to_string();
    assert!(refused.contains("is covered by Chat.Bar"), "{refused}");
    assert!(asked_since(&asked).len() > 3);
}

#[test]
fn the_ui_is_read_again_once_the_screen_has_a_size() {
    let args = UiArgs::try_parse_from(["ui", "PlayerGui", "-p", "Ann"]).unwrap();
    let no_size = json!({ "ok": true, "elements": 1, "withoutSize": true });
    let [first, second] = [1, 2].map(|count| json!({ "ok": true, "elements": count }));
    let refused = json!({ "ok": false, "error": "no PlayerGui" });
    for (recovered, answers, expected) in [
        (SCREEN, [&no_size, &second], Some(2)),
        (NO_SCREEN, [&no_size, &second], Some(1)),
        (SCREEN, [&first, &second], Some(1)),
        (SCREEN, [&no_size, &refused], None),
    ] {
        let case = format!("{recovered:?} {answers:?}");
        let answers = answers.map(Clone::clone).to_vec();
        let (bridge, _windows, _) = without_a_size("getGuiInventory", answers);
        RECOVERED.set(Some(recovered));
        let read = ui_result(&args, &bridge).ok();
        let read = read.map(|read| read["elements"].as_u64().unwrap());
        assert_eq!(read, expected, "{case}");
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
fn text_goes_into_the_named_box_and_into_nothing_else() {
    let asked = Asked::default();
    let seen = Arc::clone(&asked);
    let (bridge, _windows) = running_test(move |_, method, params| match method {
        "getGuiBounds" => {
            let class = if params["path"] == "Shop.Code" {
                "TextBox"
            } else {
                "TextButton"
            };
            json!({ "ok": true, "fullName": "Players.Ann.PlayerGui.Shop.Code", "className": class, "id": "9", "x": 1, "y": 2 })
        }
        "sendVirtualInput" => {
            let actions = params["actions"].as_array().unwrap();
            seen.lock().unwrap().extend(actions.iter().cloned());
            json!({ "ok": true, "textObserved": true })
        }
        _ => json!({ "ok": true }),
    });
    let write = |words: &[&str]| {
        let words = ["type"].iter().chain(words);
        type_result(&TypeArgs::try_parse_from(words).unwrap(), &bridge)
    };
    assert_eq!(
        write(&["-5 ü", "--path", "Shop.Code", "--enter"]).unwrap(),
        json!({
            "ok": true, "action": "type", "chars": 4, "focused": "Players.Ann.PlayerGui.Shop.Code",
            "enter": true, "inputMethod": "virtual", "textObserved": true,
        })
    );
    let wait = |ms: u64| json!({ "type": "wait", "ms": ms });
    let enter = |down: bool| json!({ "type": "key", "key": "Return", "down": down });
    let text = json!({ "type": "text", "text": "-5 ü" });
    assert_eq!(
        asked_since(&asked),
        [
            json!({ "type": "focus", "id": "9" }),
            text,
            wait(0),
            enter(true),
            wait(40),
            enter(false)
        ]
    );
    assert_eq!(write(&["a"]).unwrap()["focused"], Value::Null);
    assert_eq!(
        asked_since(&asked),
        [json!({ "type": "text", "text": "a" })]
    );
    let refused = write(&["a", "--path", "Shop.Buy"]).unwrap_err();
    assert_eq!(refused.to_string(), "Shop.Buy is not a TextBox");
    assert!(asked_since(&asked).is_empty());
}

#[test]
fn a_walk_to_what_is_streamed_out_asks_the_server_where_it_is() {
    let asked = Asked::default();
    let seen = Arc::clone(&asked);
    let (bridge, _windows) = running_test(move |runtime, method, params| match method {
        "walkCharacter" => {
            seen.lock().unwrap().push(params.clone());
            match params["whereabouts"].is_null() {
                true => json!({ "ok": false, "error": "not here", "absent": params["targets"] }),
                false => json!({ "ok": true, "reached": 1 }),
            }
        }
        "whereIs" if params["paths"][0] == "Workspace.Far" => {
            assert_eq!(runtime, "server");
            json!({ "ok": true, "lacks": {}, "places": { "Workspace.Far": [900, 5, 0] } })
        }
        "whereIs" => json!({ "ok": true, "lacks": { "Workspace.Gone": "Workspace has no Gone" } }),
        _ => json!({ "ok": true }),
    });
    let go = |words: &str| {
        let words = ["go"].into_iter().chain(words.split(' '));
        goto_result(&GotoArgs::try_parse_from(words).unwrap(), &bridge, true)
    };
    assert_eq!(go("Workspace.Far --near=-3").unwrap()["reached"], 1);
    let walks = asked_since(&asked);
    assert_eq!(walks.len(), 2);
    assert_eq!(walks[0]["near"], 0.0);
    assert_eq!(
        walks[1]["whereabouts"],
        json!({ "Workspace.Far": [900, 5, 0] })
    );
    assert_eq!(
        told(&go("Workspace.Gone").unwrap_err()),
        "Workspace has no Gone"
    );
    assert_eq!(asked_since(&asked).len(), 1);
    go("1,2,3 --pos 4,5").unwrap_err();
    assert_eq!(
        asked_since(&asked)[0]["targets"],
        json!([[1.0, 2.0, 3.0], [4.0, 5.0]])
    );
    let refused = go("Workspace.Far --near=nan").unwrap_err().to_string();
    assert!(refused.ends_with("must be finite numbers"), "{refused}");
}

#[test]
fn a_player_leaves_also_where_its_window_is_gone() {
    let players = Arc::new(Mutex::new(vec!["Ann", "Player2"]));
    let closes = Arc::new(Mutex::new(None::<TcpStream>));
    let (on_server, window) = (Arc::clone(&players), Arc::clone(&closes));
    let (bridge, mut windows) = running_test(move |runtime, _, params| {
        if params["listPlayers"] == true {
            return json!({ "ok": true, "action": "players", "players": *on_server.lock().unwrap() });
        }
        if let Some(player) = params["kickPlayer"].as_str() {
            on_server.lock().unwrap().retain(|name| *name != player);
            return json!({ "ok": true, "action": "kick", "kicked": true });
        }
        if params["leave"] == true {
            assert_eq!(runtime, "client");
            let window = window.lock().unwrap().take().unwrap();
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(50));
                window.shutdown(Shutdown::Both).unwrap();
            });
            return json!({ "ok": true, "action": "leave" });
        }
        json!({ "ok": true })
    });
    *closes.lock().unwrap() = windows.0.remove("client");
    let left = |player: &str, clients: usize| {
        json!({
            "ok": true, "action": "leave", "player": player, "kicked": true,
            "serverListsPlayer": false, "windowClosed": true, "clients": clients,
        })
    };
    assert_eq!(leave_test_result(&bridge, 1, 1.0).unwrap(), left("Ann", 1));
    assert!(!bridge.is_connected("client"));
    // The server has the player of a window that crashed until it times out.
    assert_eq!(
        leave_test_result(&bridge, 2, 0.0).unwrap(),
        left("Player2", 0)
    );
    let nobody = leave_test_result(&bridge, 2, 0.0).unwrap_err();
    assert!(told(&nobody).contains("Player2"), "{nobody:#}");
}

#[test]
fn an_older_plugin_in_a_test_is_named_instead_of_taken_for_done() {
    let (bridge, _windows) = running_test(|_, _, _| json!({ "ok": true, "action": "status" }));
    for told in [
        add_players(&bridge, "server", 1).unwrap_err(),
        server_player_names(&bridge, "server").unwrap_err(),
    ] {
        assert_eq!(told.to_string(), OLDER_PLUGIN);
    }
}

#[test]
fn players_neither_join_nor_leave_an_ordinary_play() {
    let bridge = fixture();
    let _windows = [
        edit_info("edit", 20),
        play_info("server", "edit", BRIDGE_ROLE_PLAY_SERVER, "", 20),
        play_info("client", "edit", BRIDGE_ROLE_PLAY_CLIENT, "Ann", 20),
    ]
    .map(|info| {
        answering(
            std::process::id(),
            &bridge,
            info,
            |_, _| json!({ "ok": true }),
        )
    });
    let refused = add_test_players_result(&bridge, 2, &|_| {}).unwrap_err();
    assert!(
        refused.to_string().contains("`rbx play -r -p 3`"),
        "{refused}"
    );
    let refused = leave_test_result(&bridge, 1, 0.0).unwrap_err();
    assert!(
        refused.to_string().ends_with("`rbx play -x` stops it"),
        "{refused}"
    );
}

#[test]
fn time_passes_in_the_test_until_that_ends() {
    assert_eq!(pass_time(&fixture(), 5.0), 0.0);
    let asked = Asked::default();
    let seen = Arc::clone(&asked);
    let (bridge, windows) = running_test(move |runtime, method, params| {
        if method != "passTime" {
            return json!({ "ok": true });
        }
        assert_eq!(runtime, "server");
        let seconds = params["seconds"].as_f64().unwrap();
        seen.lock().unwrap().push(json!(seconds));
        json!({ "ok": true, "skippedMs": seconds * 1000.0 })
    });
    let passed = pass_time(&bridge, 12.0);
    assert!((12.0..14.0).contains(&passed), "{passed}");
    let slices = asked_since(&asked);
    assert!(slices.len() > 1, "another wait gets its turn: {slices:?}");
    windows.0["server"].shutdown(Shutdown::Both).unwrap();
    let started = Instant::now();
    assert!(pass_time(&bridge, 12.0) < 12.0);
    assert!(started.elapsed() < Duration::from_secs(11));
}

#[test]
fn an_instance_of_a_running_test_is_written_as_a_model() {
    use rbx_dom_weak::{InstanceBuilder, WeakDom};
    let tower = InstanceBuilder::new("Model").with_name("Tower");
    let part = InstanceBuilder::new("Part").with_name("Door");
    let dom = WeakDom::new(InstanceBuilder::new("DataModel").with_child(tower.with_child(part)));
    let mut model = Vec::new();
    rbx_binary::to_writer(&mut model, &dom, dom.root().children()).unwrap();
    let packed = base64::encode(&model);
    let (bridge, _windows) = running_test(move |runtime, method, params| {
        if method != "packModel" {
            return json!({ "ok": true });
        }
        assert_eq!(
            (runtime, &params["path"]),
            ("client", &json!("Workspace.Tower"))
        );
        let start = params["chunkStart"].as_u64().unwrap() as usize;
        let end = (start + 99).min(packed.len());
        json!({
            "start": start, "nextStart": end + 1, "total": packed.len(),
            "chunk": packed[start - 1..end],
        })
    });
    let file = temp_dir("play-model").join("Tower.rbxm");
    let asked = json!({ "path": "Workspace.Tower", "client": true, "output": file });
    let done = play_model(&asked, &bridge).unwrap();
    assert_eq!(done, json!({ "ok": true, "output": file, "instances": 2 }));
    assert_eq!(fs::read(&file).unwrap(), model);
}

fn run_luau(bridge: &BridgeServer, words: &[&str]) -> Result<Value> {
    let words = ["l"].iter().chain(words);
    execute_luau_result(ExecuteLuauArgs::try_parse_from(words).unwrap(), bridge)
}

#[test]
fn a_runner_is_collected_where_it_runs() {
    let (bridge, _windows) = running_test(|runtime, _, params| {
        let name = params["name"].as_str().unwrap_or_default();
        match (runtime, name) {
            ("client", "fps") => json!({ "ok": true, "context": "client", "results": [60] }),
            ("client", "broken") => {
                json!({ "ok": false, "context": "client", "error": "Renium:1: oh no" })
            }
            _ => {
                json!({ "ok": false, "context": "server", "error": format!("No detached runner named {name}") })
            }
        }
    });
    assert_eq!(
        run_luau(&bridge, &["--collect", "fps"]).unwrap()["results"],
        json!([60])
    );
    let refused = |words: &[&str]| told(&run_luau(&bridge, words).unwrap_err());
    let missing = refused(&["--collect", "fps", "--server"]);
    assert!(
        missing.contains("play server") && missing.contains("No detached runner named fps"),
        "{missing}"
    );
    let missing = refused(&["--collect", "other"]);
    assert!(missing.contains("play server"), "{missing}");
    assert!(refused(&["--collect", "broken"]).contains("[play client]"));
    assert!(refused(&["--collect", "broken", "-p", "Ann"]).contains("[client Ann]"));
    for name in ["a\nb", " ", &"n".repeat(65)] {
        let refused = refused(&["--collect", name]);
        assert_eq!(
            refused,
            "A runner's name is one line of up to 64 characters"
        );
    }
}

#[test]
fn code_for_a_player_waits_until_they_have_joined() {
    let bridge = fixture();
    let own = std::process::id();
    let window = |runtime: &'static str, role: &str, player: &str| {
        let info = play_info(runtime, "edit", role, player, 20);
        answering(
            own,
            &bridge,
            info,
            move |_, _| json!({ "ok": true, "context": runtime, "results": [runtime] }),
        )
    };
    let _server = window("server", BRIDGE_ROLE_PLAY_SERVER, "");
    thread::scope(|scope| {
        let asks = scope.spawn(|| run_luau(&bridge, &["-p", "Ann", "return 1"]));
        thread::sleep(Duration::from_millis(200));
        let _ann = window("client", BRIDGE_ROLE_PLAY_CLIENT, "Ann");
        let done = asks.join().unwrap().unwrap();
        assert_eq!(done["results"], json!(["client"]));
    });
}

#[test]
fn the_name_of_a_player_is_waited_for_only_until_it_is_told() {
    let bridge = fixture();
    let info = play_info("client", "edit", BRIDGE_ROLE_PLAY_CLIENT, "Ann", 20);
    let _ann = answering(std::process::id(), &bridge, info, |_, _| Value::Null);
    let asked = Instant::now();
    assert_eq!(
        client_player_name(&bridge, "client").as_deref(),
        Some("Ann")
    );
    assert!(asked.elapsed() < Duration::from_secs(4));
}

#[test]
fn what_an_input_command_has_no_value_for_is_left_out_where_it_says_so() {
    crate::daemon::TEST_DAEMON.set(Some(|_, _| json!({ "player": null, "at": [1, 2, 3] })));
    let answer = |compact| {
        let bridge = BridgeConnectionArgs::local(1.0);
        input_command_result(op::GOTO, json!({}), &bridge, compact).unwrap()
    };
    assert_eq!(answer(true), json!({ "at": [1, 2, 3] }));
    assert_eq!(answer(false), json!({ "player": null, "at": [1, 2, 3] }));
    crate::daemon::TEST_DAEMON.set(None);
}

#[test]
fn code_runs_on_the_side_of_a_running_play_it_names() {
    let (bridge, _windows) = running_test(
        |runtime, _, _| json!({ "ok": true, "context": runtime, "results": [runtime] }),
    );
    for (side, runs_in) in [
        (None, "server"),
        (Some("--server"), "server"),
        (Some("--client"), "client"),
        (Some("--edit"), "edit"),
    ] {
        let words = side.into_iter().chain(["return 1"]).collect::<Vec<_>>();
        let done = run_luau(&bridge, &words).unwrap();
        assert_eq!(done["results"], json!([runs_in]), "{side:?}");
    }
}

#[test]
fn a_file_with_a_byte_order_mark_runs_as_it_is_written() {
    let asked = Asked::default();
    let seen = Arc::clone(&asked);
    let (bridge, _windows) = running_test(move |_, method, params| {
        if method == "executeLuau" {
            seen.lock().unwrap().push(params.clone());
        }
        json!({ "ok": true, "context": "server", "results": [1] })
    });
    let file = temp_dir("luau-mark").join("Count.luau");
    fs::write(&file, "\u{feff}return 1").unwrap();
    let done = run_luau(&bridge, &["-f", file.to_str().unwrap()]).unwrap();
    assert_eq!(done["results"], json!([1]));
    let sent = asked_since(&asked);
    assert_eq!(sent[0]["file"], "Count.luau");
    let code = sent[0]["code"].as_str().unwrap();
    assert!(
        code.contains("return 1") && !code.contains('\u{feff}'),
        "{code}"
    );
}

#[test]
fn a_collected_run_too_long_for_one_line_is_told_in_lines() {
    let result = json!({
        "ok": true, "done": false, "output": [{ "type": "print", "message": "began" }],
        "state": { "Coins": 3 }, "results": [1, "two"],
    });
    let text = collected_text(&result);
    let lines = text.lines().collect::<Vec<_>>();
    let status: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(status, json!({ "ok": true, "done": false }));
    assert_eq!(lines[1..3], ["[print] began", "state:"]);
    assert!(text.contains("Coins"), "{text}");
    assert!(text.ends_with("results:\n1\ntwo"), "{text}");
}

#[test]
fn a_long_answer_is_kept_in_the_project_it_was_asked_in() {
    if !runs_in_its_own_process(
        "studio::automation::command_tests::a_long_answer_is_kept_in_the_project_it_was_asked_in",
    ) {
        return;
    }
    let project = project_dir("long-answer");
    let below = project.join("src");
    fs::create_dir_all(&below).unwrap();
    std::env::set_current_dir(&below).unwrap();
    let long = format!("first\n{}\nlast", "row of a long list\n".repeat(4000));
    let print = || print_luau_text(&[], &long, &[], None);
    let (done, _, text) = capture_output(CaptureMode::Text, print);
    done.unwrap();
    assert!(text.starts_with("first\n") && text.trim_end().ends_with("\nlast"));
    assert!(text.len() < long.len() / 2, "{}", text.len());
    let kept = fs::read_dir(project.join(".renium/cache")).unwrap();
    let kept = kept.map(|file| file.unwrap().path()).collect::<Vec<_>>();
    assert_eq!(kept.len(), 1);
    assert_eq!(fs::read_to_string(&kept[0]).unwrap(), format!("{long}\n"));
    let named = kept[0].file_name().unwrap().to_str().unwrap();
    assert!(text.contains(named), "{text}");

    let out = Path::new("told.txt");
    let print = || {
        print_luau_text(
            &["said".to_owned()],
            "body",
            &["server: 1".to_owned()],
            Some(out),
        )
    };
    let (_, _, text) = capture_output(CaptureMode::Text, print);
    assert_eq!(
        text.trim_end(),
        "said\n1 line (4 characters) written to told.txt\nserver: 1"
    );
    assert_eq!(fs::read_to_string(out).unwrap(), "body\n");
}

#[test]
fn open_conflicts_are_told_with_how_to_decide_them() {
    let finish = |result: Value| {
        let mut done = None;
        let told = crate::app::output::capture_json_output(|| {
            done = Some(finish_studio_change_state_command(
                op::LIVE_START,
                false,
                result,
                false,
            ));
            Ok(())
        });
        (told.unwrap(), done.unwrap().unwrap_err())
    };
    let conflicts = json!([{ "id": "c1", "path": "ServerScriptService.Round" }]);
    let (told, failed) = finish(json!({
        "ok": false, "error": "Both changed",
        "daemon": { "resolutionRequired": true, "conflicts": conflicts, "moreConflicts": 4 },
    }));
    assert!(failed.is::<ReportedFailure>());
    assert_eq!(
        (&told["error"], &told["conflicts"], &told["moreConflicts"]),
        (&json!("Both changed"), &conflicts, &json!(4))
    );
    let next = told["next"].as_str().unwrap();
    assert!(
        next.starts_with(DECIDE_CONFLICTS) && next.contains("4 more conflicts"),
        "{next}"
    );
    let (_, failed) = finish(json!({
        "ok": false, "error": "Both changed", "daemon": { "resolutionRequired": true, "conflicts": [] },
    }));
    assert!(
        failed.to_string().contains("rbx lon --prefer studio"),
        "{failed}"
    );
}

#[test]
fn the_windows_of_one_studio_are_listed_without_what_they_share() {
    let listed = || {
        [
            json!({
                "role": "edit", "pid": 7, "placeName": "Shop.rbxl", "localFile": "/games/Shop.rbxl",
                "runtimeId": "a", "launchNonce": "n",
            }),
            json!({
                "role": "play-client", "pid": 7, "placeName": "Shop.rbxl", "playerName": "Ann",
                "playerUserId": 5, "launchEditRuntimeId": "a", "localFile": "/other/Old.rbxl",
            }),
        ]
    };
    let mut clients = listed();
    assert!(compact_one_studio_clients(&mut clients));
    assert_eq!(
        clients,
        [
            json!({ "role": "edit", "pid": 7, "placeName": "Shop.rbxl" }),
            json!({ "role": "play-client", "playerName": "Ann" }),
        ]
    );
    let mut two = listed();
    two[1]["pid"] = json!(8);
    let whole = two.clone();
    assert!(!compact_one_studio_clients(&mut two) && !compact_one_studio_clients(&mut []));
    assert_eq!(two, whole);
}

#[test]
fn a_start_that_finds_a_test_says_that_nothing_was_started() {
    let status = json!({ "ok": true, "running": true, "launchNonce": "n" });
    let found = already_running_result(status, "no-window");
    assert_eq!(
        (&found["alreadyRunning"], &found["running"]),
        (&json!(true), &json!(true))
    );
    assert_eq!(found["startNote"], ALREADY_RUNNING_NOTE);
}

#[test]
fn a_film_plays_the_effect_it_shows_and_says_what_is_wrong_with_it() {
    let asked = Asked::default();
    let seen = Arc::clone(&asked);
    let (bridge, _windows) = running_test(move |runtime, method, params| {
        assert_eq!(runtime, "client");
        seen.lock().unwrap().push(json!([method, params]));
        match method {
            "looks" => {
                json!({ "ok": true, "world": [{ "w": 9, "t": "Workspace.Fire: 3 emitters have no texture" }] })
            }
            _ if params["token"] == "gone" => json!({ "ok": false, "error": "The view is gone" }),
            _ => json!({ "ok": true, "startedUnixMs": 5 }),
        }
    });
    let view = |token: &str, said: Value| View {
        token: json!(token),
        exact: String::new(),
        runtime: "client".into(),
        target: BridgeTarget::Client,
        player: None,
        said,
        ahead: None,
        level: None,
        undressed: false,
    };
    let fire = view("7", json!({ "lookAt": "Workspace.Fire" }));
    assert_eq!(fire.play(&bridge).unwrap()["startedUnixMs"], 5);
    let faults = fire.faults(&bridge).unwrap();
    assert_eq!(faults, ["Workspace.Fire: 3 emitters have no texture"]);
    assert_eq!(
        asked_since(&asked),
        [
            json!(["cameraCapture", { "action": "play", "token": "7" }]),
            json!(["looks", { "world": true, "target": "Workspace.Fire" }]),
        ]
    );
    assert_eq!(
        view("7", json!({})).faults(&bridge),
        None,
        "it shows a place"
    );
    let gone = view("gone", json!({})).play(&bridge).unwrap_err();
    assert!(told(&gone).contains("The view is gone"), "{gone:#}");
}

#[test]
fn a_slow_stop_says_what_it_waited_for() {
    let ago = |seconds| SystemTime::now() - Duration::from_secs(seconds);
    let waits = [
        "Save: BindToClose".to_owned(),
        "Log: BindToClose".to_owned(),
    ];
    assert_eq!(
        stop_waited_for(&waits, true, ago(4)).unwrap(),
        "Save: BindToClose; Log: BindToClose"
    );
    assert_eq!(
        stop_waited_for(&[], false, ago(4)).unwrap(),
        "the test was still starting; Studio took 4 s to end it"
    );
    assert_eq!(stop_waited_for(&[], true, ago(4)), None);
    assert_eq!(
        stop_waited_for(&[], true, ago(12)).unwrap(),
        "Studio took 12 s to end the test"
    );
}

#[test]
fn a_player_the_server_keeps_is_told_with_why_it_was_not_kicked() {
    let (bridge, _windows) = running_test(|_, _, params| {
        if params["listPlayers"] == true {
            return json!({ "ok": true, "action": "players", "players": ["Ann"] });
        }
        if params["kickPlayer"] == "Ann" {
            return json!({ "ok": true, "action": "kick", "kicked": false, "kickError": "Kick is locked" });
        }
        json!({ "ok": true, "action": "leave" })
    });
    let kept = told(&leave_test_result(&bridge, 1, 1.0).unwrap_err());
    assert!(
        kept.contains("Ann was kicked and is still in the server's Players after 10 s")
            && kept.ends_with("(Kick failed: Kick is locked)"),
        "{kept}"
    );
}

#[test]
fn a_window_of_a_test_that_does_nothing_is_found_and_players_wait_for_their_server() {
    let mut processes = [(); 2].map(|()| crate::tests::support::sleeper());
    let [server, player] = [processes[0].id(), processes[1].id()];
    let mut watch = LaunchWatch::new(&fixture(), "none");
    watch.windows.roles = HashMap::from([
        (server, BRIDGE_ROLE_PLAY_SERVER),
        (player, BRIDGE_ROLE_PLAY_CLIENT),
    ]);
    let mut stands = |clients: &[Value]| {
        let looks = 0..LOOKS_AT_STANDSTILL + 5;
        looks
            .into_iter()
            .find_map(|_| watch.standing_still(clients))
    };
    let connected = |pid: u32, role: &str| json!({ "pid": pid, "role": role });
    let serves = connected(server, BRIDGE_ROLE_PLAY_SERVER);
    let plays = connected(player, BRIDGE_ROLE_PLAY_CLIENT);
    assert_eq!(stands(&[]), Some((server, BRIDGE_ROLE_PLAY_SERVER)));
    assert_eq!(
        stands(std::slice::from_ref(&serves)),
        Some((player, BRIDGE_ROLE_PLAY_CLIENT))
    );
    assert_eq!(stands(&[serves, plays]), None);
    for process in &mut processes {
        process.kill().unwrap();
        process.wait().unwrap();
    }
}

#[test]
fn an_answer_to_a_question_of_studio_needs_no_turn_and_work_in_a_panel_does() {
    use super::plugins::is_an_answer;
    for answers in [json!({}), json!({ "name": "Save" }), json!({ "all": true })] {
        assert!(is_an_answer(&answers), "{answers}");
    }
    for works in [
        json!({ "name": "Shop", "look": true }),
        json!({ "name": "Shop", "close": true }),
        json!({ "name": "Shop", "actions": [{ "click": "Buy" }] }),
        json!({ "name": "Open", "files": ["a.rbxm"] }),
        json!({ "name": "Shop", "player": "Ann" }),
        json!({ "look": "no switch" }),
    ] {
        assert!(!is_an_answer(&works), "{works}");
    }
}

#[test]
fn a_test_goes_on_where_only_the_edit_window_takes_it_for_ended() {
    let runs = Arc::new(Mutex::new(true));
    let server_runs = Arc::clone(&runs);
    let (bridge, _windows) = running_test(move |runtime, _, _| match runtime {
        "edit" => json!({
            "ok": true, "running": false, "endedLaunchNonce": "launch-edit",
            "lastTest": { "mode": "multi", "players": 1 },
        }),
        "server" => json!({ "ok": true, "running": *server_runs.lock().unwrap() }),
        _ => json!({ "ok": true, "running": true }),
    });
    assert!(test_goes_on(&bridge, "edit"));
    let status = PlayState::read(&bridge, "edit", None).unwrap().status;
    assert_eq!(
        (&status["mode"], &status["players"], &status["launchNonce"]),
        (&json!("multi"), &json!(1), &json!("launch-edit"))
    );
    *runs.lock().unwrap() = false;
    assert!(!test_goes_on(&bridge, "edit"));
    assert!(!test_goes_on(&bridge, "gone"));
}

#[test]
fn a_wait_on_a_server_that_answers_nothing_ends_with_its_time() {
    let (bridge, _windows) = running_test(|runtime, _, _| {
        if runtime == "server" {
            thread::sleep(Duration::from_secs(60));
        }
        json!({ "ok": true, "running": true })
    });
    let words = [
        "wait",
        "workspace.Round.Value",
        "--server",
        "--timeout",
        "1",
    ];
    let args = WaitUntilArgs::try_parse_from(words).unwrap();
    let began = Instant::now();
    let told = wait_until_result(&args, &bridge).unwrap();
    assert!(began.elapsed() < Duration::from_secs(30));
    assert_eq!(
        (&told["ok"], &told["timedOut"], &told["condition"]),
        (&json!(false), &json!(true), &json!("workspace.Round.Value"))
    );
    let error = told["error"].as_str().unwrap();
    assert!(error.starts_with("Timed out after 1s: "), "{told}");
}
