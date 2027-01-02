//! `rbx sp` in the window of a Studio that a stand-in answers for.
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use super::play_state_tests::answering;
use super::plugins::{answer_beside, answer_question, close_notice, open_question, plugins_result};
use super::*;
use crate::automation::commands::input_actions;
use crate::studio::bridge::routing_tests::{edit_info, fixture};
use crate::studio::native::serializer::stand_in;
use crate::tests::support::{temp_dir, told};

/// What Studio has open, and what it was asked to do.
struct Fake {
    windows: Vec<Value>,
    /// The things in the window with this ID.
    shows: BTreeMap<&'static str, Value>,
    commands: Value,
    menus: Value,
    /// The buttons, the menu and the question of its plugins.
    shown: Value,
    panels: Value,
    asked: Vec<String>,
    does: fn(&mut Self, &str, &str),
}

struct Desk {
    bridge: BridgeServer,
    pid: u32,
    fake: Arc<Mutex<Fake>>,
}

fn window(id: &str, kind: &str, title: &str) -> Value {
    json!({ "id": id, "kind": kind, "shown": true, "title": title, "name": "", "at": [0, 0, 300, 200] })
}

/// A window's things, each in its whole.
fn things(all: &[Value]) -> Value {
    let whole = json!({ "up": 0, "role": 10, "at": [0, 0, 300, 200] });
    let all = all.iter().cloned().map(|mut thing| {
        if thing["up"].is_null() {
            thing["up"] = json!(1);
        }
        thing
    });
    [whole].into_iter().chain(all).collect()
}

fn button(text: &str, top: u32) -> Value {
    json!({ "role": 43, "at": [10, top, 80, 20], "text": text })
}

fn desk(does: fn(&mut Fake, &str, &str)) -> Desk {
    static PID: AtomicU32 = AtomicU32::new(4_100_000_001);
    let pid = PID.fetch_add(1, Ordering::Relaxed);
    let fake = Arc::new(Mutex::new(Fake {
        windows: vec![window("main", "main", "Park - Roblox Studio")],
        shows: BTreeMap::from([("main", things(&[]))]),
        commands: json!([]),
        menus: json!([]),
        shown: json!({}),
        panels: json!([]),
        asked: Vec::new(),
        does,
    }));
    let studio = Arc::clone(&fake);
    stand_in::put(pid, move |request| {
        let mut fake = studio.lock().unwrap();
        let (verb, rest) = request.split_once('\n').unwrap_or((request, ""));
        Ok(match verb {
            "windows" => json!({ "coming": false, "windows": fake.windows }),
            "commands" => fake.commands.clone(),
            "menus" => fake.menus.clone(),
            "list" => fake.shown.clone(),
            "question" => json!({ "question": fake.shown["question"] }),
            "read" => match fake.shows.get(rest) {
                Some(items) => json!({ "items": items, "cut": false }),
                None => bail!("no window {rest}"),
            },
            _ => {
                fake.asked.push(request.to_owned());
                let does = fake.does;
                does(&mut fake, verb, rest);
                json!({ "width": 30, "height": 20, "engines": [
                    { "view": 1, "name": "rplg_sabuiltin_Ribbon.rbxm_SystemMenu", "at": [0, 0, 9, 9] },
                ] })
            }
        }
        .to_string())
    });
    let bridge = fixture();
    let plugin = Arc::clone(&fake);
    answering(
        pid,
        &bridge,
        edit_info("edit", 20),
        move |method, _| match method {
            "pluginPanels" => json!({ "ok": true, "panels": plugin.lock().unwrap().panels }),
            _ => json!({ "ok": false, "error": "No such panel" }),
        },
    );
    Desk { bridge, pid, fake }
}

impl Desk {
    fn fake(&self) -> std::sync::MutexGuard<'_, Fake> {
        self.fake.lock().unwrap()
    }

    fn sp(&self, name: &str, more: Value) -> Result<Value> {
        let mut asked = more;
        asked["name"] = json!(name);
        plugins_result(&asked, &self.bridge)
    }

    fn act(&self, name: &str, words: &[&str]) -> Result<Value> {
        let words = words
            .iter()
            .map(|word| (*word).to_owned())
            .collect::<Vec<_>>();
        self.sp(name, json!({ "actions": input_actions(&words)? }))
    }

    /// What was asked since the last look, without who gets the focus back.
    fn asked(&self) -> Vec<String> {
        let mut asked = std::mem::take(&mut self.fake().asked);
        asked.retain(|request| request != "done");
        asked
    }
}

#[test]
fn a_panel_of_studio_opens_by_its_command_and_is_worked_in() {
    let desk = desk(|fake, verb, rest| match verb {
        "trigger" => {
            fake.windows.push(window("7", "panel", "Explorer / Client"));
            fake.shows.insert("7", things(&[button("Sort", 10)]));
            fake.commands[0]["checked"] = json!(true);
        }
        "input" if rest.contains(" 3 1 ") => {
            fake.shows
                .insert("7", things(&[button("Sort", 10), button("By Name", 40)]));
            fake.windows.push(window("8", "window", "Sorted"));
            fake.shows.insert("8", things(&[button("OK", 10)]));
        }
        "close" => fake.windows.retain(|window| window["id"] != rest),
        _ => {}
    });
    desk.fake().commands = json!([
        { "id": "viewExplorer", "text": "E&xplorer" },
        { "id": "save", "text": "Save", "enabled": false },
    ]);
    let refused = desk.sp("save", json!({})).unwrap_err();
    assert_eq!(refused.to_string(), "\"Save\" is disabled right now");

    let done = desk.sp("explorer", json!({})).unwrap();
    assert_eq!(
        desk.asked(),
        ["files\nown", "trigger\nviewExplorer", "files\nsystem"]
    );
    assert_eq!(done["pressed"], "Explorer");
    assert_eq!(done["now"], json!(["Explorer (on)"]));
    let shows = json!(["Sort [button]"]);
    assert_eq!(
        (&done["opened"][0]["panel"], &done["opened"][0]["shows"]),
        (&json!("Explorer / Client"), &shows)
    );

    // It is open now, so its command would close it.
    assert_eq!(desk.sp("Explorer", json!({})).unwrap()["shows"], shows);
    assert_eq!(
        desk.sp("Explorer", json!({ "look": true })).unwrap()["shows"],
        shows
    );
    assert!(desk.asked().is_empty());

    let done = desk.act("Explorer", &["click", "Sort"]).unwrap();
    assert_eq!(done["changed"], json!(["By Name [button]"]));
    assert_eq!(done["opened"][0]["panel"], "Sorted");
    let input = |events: &str| format!("input\n7\n{events}");
    assert_eq!(
        desk.asked(),
        [
            "files\nown".to_owned(),
            input("mouse 50 20 0 5 0 0"),
            input("mouse 50 20 1 2 1 0"),
            input("mouse 50 20 0 3 1 0"),
            input("leave"),
            "files\nsystem".to_owned(),
        ]
    );
    // A button in the dialog in front is found by its name alone.
    desk.fake().does = |fake, verb, _| {
        (verb == "input").then(|| fake.windows.retain(|window| window["id"] != "8"));
    };
    let done = desk.sp("OK", json!({})).unwrap();
    assert_eq!(
        (&done["panel"], &done["nowClosed"]),
        (&json!("Sorted"), &json!(["Sorted"]))
    );
    desk.asked();
    // So is one of the main window.
    desk.fake()
        .shows
        .insert("main", things(&[button("Run", 10)]));
    desk.sp("Run", json!({})).unwrap();
    assert_eq!(desk.asked()[2], "input\nmain\nmouse 50 20 1 2 1 0");

    desk.fake().does = |fake, _, rest| fake.windows.retain(|window| window["id"] != rest);
    let done = desk.sp("Explorer", json!({ "close": true })).unwrap();
    assert_eq!(
        done,
        json!({ "ok": true, "panel": "Explorer / Client", "closed": true })
    );
    assert_eq!(desk.asked(), ["close\n7"]);
    let refused = desk.sp("Explorer", json!({ "close": true })).unwrap_err();
    assert!(told(&refused).contains("No such panel"), "{refused:#}");
}

#[test]
fn a_panel_behind_another_comes_to_the_front_by_its_tab() {
    let desk = desk(|fake, verb, rest| {
        if verb == "input" && rest.starts_with("main\n") {
            fake.windows[1]["shown"] = json!(true);
        }
    });
    {
        let mut fake = desk.fake();
        let mut behind = window("7", "panel", "Output");
        behind["shown"] = json!(false);
        fake.windows.push(behind);
        fake.shows.insert(
            "7",
            things(&[json!({ "role": 41, "at": [0, 0, 90, 20], "text": "ready" })]),
        );
        fake.shows.insert(
            "main",
            things(&[json!({ "role": 37, "at": [20, 20, 40, 20], "text": "Output" })]),
        );
    }
    assert_eq!(
        desk.sp("output", json!({})).unwrap()["shows"],
        json!(["ready"])
    );
    assert_eq!(desk.asked()[0], "input\nmain\nmouse 40 30 0 5 0 0");
}

#[test]
fn a_list_of_everything_has_studios_windows_and_commands() {
    let desk = desk(|_, _, _| {});
    {
        let mut fake = desk.fake();
        let mut behind = window("7", "panel", "Output");
        behind["shown"] = json!(false);
        fake.windows.push(behind);
        fake.windows.push(window("8", "panel", "Tags"));
        fake.panels = json!([{ "name": "Tags", "open": true, "shows": [] }]);
        fake.commands = json!([{ "id": "a", "text": "&Save" }, { "id": "a", "text": "Save" }]);
        fake.shown = json!({ "buttons": [{ "id": "user_Fruit.lua_Tools_open", "text": "Fruit" }] });
    }
    let list = |all: bool| plugins_result(&json!({ "all": all }), &desk.bridge).unwrap();
    let all = list(true);
    assert_eq!(all["windows"], json!(["Studio", "Output (behind)"]));
    assert_eq!(all["commands"], json!(["Save"]));
    let short = list(false);
    assert_eq!(short["buttons"], json!({ "Fruit.lua": ["Fruit"] }));
    assert_eq!(short["panels"], json!(["Tags (open)"]));
    assert!(
        short["windows"].is_null() && short["note"].as_str().unwrap().starts_with("--all lists")
    );
}

#[test]
fn files_go_to_the_dialog_that_a_button_opens() {
    let desk = desk(|fake, verb, _| match verb {
        "press" => fake.shown["question"] = json!({ "id": "9", "file": true, "title": "Open" }),
        "fill" => {
            fake.shown["question"] = Value::Null;
            fake.shown["buttons"][0]["checked"] = json!(true);
        }
        _ => {}
    });
    desk.fake().shown =
        json!({ "buttons": [{ "id": "user_Fruit.lua_Tools_open", "text": "Fruit" }] });
    let files = ["one.rbxm", "two.rbxm"].map(|name| temp_dir("files").join(name));
    let done = desk.sp("Fruit", json!({ "files": files })).unwrap();
    assert_eq!(
        done,
        json!({ "ok": true, "pressed": "Fruit", "now": ["Fruit (on)"] })
    );
    let asked = desk.asked();
    assert_eq!(
        asked[..2],
        ["files\nown", "press\nuser_Fruit.lua_Tools_open"]
    );
    assert!(
        asked[2].starts_with("fill\n\"") && asked[2].ends_with("/two.rbxm\""),
        "{asked:?}"
    );
    assert!(asked[2].contains("/one.rbxm\" \""), "{asked:?}");
    assert_eq!(asked[3], "files\nsystem");
}

#[test]
fn a_question_is_told_with_its_answers_and_takes_one_of_them() {
    let desk = desk(|fake, verb, _| {
        (verb == "press").then(|| fake.shown["question"] = Value::Null);
    });
    let pid = desk.pid;
    assert_eq!(open_question(pid).unwrap(), None);
    assert_eq!(answer_beside(pid, None).unwrap(), None);
    let nothing = answer_question(pid, "Save").unwrap_err();
    assert_eq!(nothing.to_string(), "Studio's window asks nothing now");

    let ask = || {
        desk.fake().shown["question"] = json!({
            "id": "9", "title": "Save changes?",
            "answers": [{ "id": "answer:0", "text": "&Save" }, { "id": "answer:1", "text": "&Later", "enabled": false }],
        });
    };
    ask();
    let told = answer_beside(pid, None).unwrap().unwrap();
    assert_eq!(told["question"], "Save changes?");
    assert_eq!(
        told["answers"],
        json!(["Save", "Later (disabled)", "Cancel"])
    );
    for name in ["Later", "Yes"] {
        let refused = answer_beside(pid, Some(name)).unwrap_err();
        assert_eq!(
            refused.to_string(),
            format!("Studio takes no answer \"{name}\" now, only: Save, Later (disabled), Cancel")
        );
    }
    assert!(desk.asked().is_empty());
    assert_eq!(
        answer_beside(pid, Some("save")).unwrap(),
        Some(json!({ "ok": true, "pressed": "save" }))
    );
    ask();
    assert!(answer_question(pid, "cancel").unwrap());
    ask();
    desk.fake().shown["question"]["answers"] = json!([{ "id": "answer:7", "text": "OK" }]);
    close_notice(pid).unwrap();
    assert_eq!(
        desk.asked(),
        ["press\nanswer:0", "press\ncancel", "press\nanswer:7"]
    );
}

#[test]
fn a_question_that_an_engine_draws_is_read_from_its_window() {
    let desk = desk(|fake, verb, rest| {
        if verb == "input" && rest.contains(" 3 1 ") {
            fake.shown["question"] = Value::Null;
        }
    });
    {
        let mut fake = desk.fake();
        fake.shown["question"] = json!({ "id": "9", "name": "rplg_sabuiltin_Dialog.rbxm_Publish" });
        let says = json!({ "role": 41, "at": [10, 10, 200, 20], "text": "Publish this place?" });
        fake.shows
            .insert("9", things(&[says, button("Publish", 50)]));
    }
    let question = open_question(desk.pid).unwrap().unwrap();
    assert!(question.is_drawn);
    assert_eq!(question.text, "Publish: Publish this place?");
    assert_eq!(question.answers, ["Publish", "Cancel"]);
    assert!(!answer_question(desk.pid, "Publish").unwrap());
    assert_eq!(desk.asked()[0], "input\n9\nmouse 50 60 0 5 0 0");
}

#[test]
fn a_menu_is_listed_and_one_that_is_open_takes_the_press() {
    let desk = desk(|fake, verb, _| {
        if matches!(verb, "input" | "close") {
            fake.windows.retain(|window| window["kind"] != "menu");
        }
    });
    desk.fake().menus = json!([{ "id": "m", "text": "&File", "items": [
        { "id": "m:1", "text": "Open..." }, { "id": "m:2", "text": "Recent", "items": [{ "id": "m:3", "text": "Park" }] },
    ] }]);
    let done = desk.sp("File", json!({})).unwrap();
    assert_eq!(done["menu"], json!(["Open...", "Recent > (Park)"]));
    let unknown = desk.sp("Flie", json!({})).unwrap_err().to_string();
    assert!(unknown.starts_with("No plugin shows a button"), "{unknown}");

    let open = || {
        let mut fake = desk.fake();
        fake.windows.push(window("5", "menu", ""));
        let rename = json!({ "role": 12, "at": [0, 0, 90, 20], "text": "Rename" });
        fake.shows.insert("5", things(&[rename]));
    };
    open();
    let done = desk.sp("Rename", json!({})).unwrap();
    assert_eq!(done["nowClosed"], json!(["menu"]));
    let asked = desk.asked();
    assert!(!asked.contains(&"input\n5\nleave".to_owned()), "{asked:?}");
    open();
    assert_eq!(desk.sp("cancel", json!({})).unwrap()["closed"], true);
    assert_eq!(desk.asked(), ["close\n5"]);

    // A press beside an open menu would only close that.
    open();
    desk.fake()
        .shows
        .insert("main", things(&[button("Run", 10)]));
    let done = desk.act("Studio", &["click", "Run"]).unwrap();
    assert_eq!(done["nowClosed"], json!(["menu"]));
    assert_eq!(desk.asked()[0], "close\n5");
}

#[test]
fn what_is_scrolled_away_is_brought_into_view_before_a_press() {
    let desk = desk(|fake, verb, rest| {
        if verb == "input" && rest.contains("wheel") {
            let row = fake.shows.get_mut("7").unwrap()[2]["at"]
                .as_array_mut()
                .unwrap();
            row[1] = json!(row[1].as_f64().unwrap() - 120.0);
        }
    });
    {
        let mut fake = desk.fake();
        fake.windows.push(window("7", "panel", "Toolbox"));
        let list = json!({ "role": 10, "at": [0, 0, 300, 200] });
        let mut row = button("Tree", 400);
        row["up"] = json!(2);
        fake.shows.insert("7", things(&[list, row]));
    }
    let seen = desk.sp("Toolbox", json!({})).unwrap();
    assert_eq!((&seen["shows"], &seen["away"]), (&json!([]), &json!(1)));
    desk.act("Toolbox", &["click", "Tree"]).unwrap();
    let asked = desk.asked();
    let wheel = "input\n7\nmouse 150 100 0 5 0 0\nwheel 150 100 0 0 -120";
    assert_eq!(asked[1..3], [wheel, wheel]);
    assert_eq!(asked[3], "input\n7\nmouse 50 170 0 5 0 0");
}

#[test]
fn keys_and_text_reach_a_window_as_qt_takes_them() {
    let desk = desk(|_, _, _| {});
    {
        let mut fake = desk.fake();
        fake.windows.push(window("7", "panel", "Toolbox"));
        let search = json!({ "role": 42, "at": [0, 0, 100, 20], "name": "Search", "value": "old", "line": true });
        let mut off = button("Insert", 40);
        off["state"] = json!(1);
        fake.shows.insert("7", things(&[search, off]));
    }
    let typed = |words: &[&str]| {
        desk.act("Toolbox", words).unwrap();
        let asked = desk.asked().join("\n");
        let keys = asked.lines().filter(|line| line.starts_with("key "));
        // The code of the system's own differs from one to the next.
        let keys = keys.map(|line| {
            let words = line.splitn(7, ' ').collect::<Vec<_>>();
            [words[1], words[2], words[5], words[6]].join(" ")
        });
        keys.collect::<Vec<_>>()
    };
    assert_eq!(
        typed(&["text", "a\n"]),
        ["6 65 0 a", "7 65 0 a", "6 16777220 0 ", "7 16777220 0 "]
    );
    // In a box that was clicked it takes the place of what is there.
    let over = typed(&["click", "Search", "text", "é"]);
    assert_eq!(over.len(), 6);
    assert!(
        over[1].starts_with("6 65 ") && !over[1].ends_with(" 0 a"),
        "{over:?}"
    );
    assert_eq!(over[4], "6 233 0 é");

    let refused = |words: &[&str]| told(&desk.act("Toolbox", words).unwrap_err());
    assert_eq!(
        refused(&["click", "Insert"]),
        "\"Toolbox\": \"Insert\" is disabled right now"
    );
    let waited = refused(&["wait-for", "Done", "0.2"]);
    assert!(
        waited.contains("s for Done. It shows: Search [box] \"old\", Insert"),
        "{waited}"
    );
}

#[test]
fn a_drag_moves_from_one_thing_to_the_other_with_the_button_down() {
    let desk = desk(|_, _, _| {});
    {
        let mut fake = desk.fake();
        fake.windows.push(window("7", "panel", "Explorer"));
        fake.shows
            .insert("7", things(&[button("Part", 10), button("Model", 110)]));
    }
    desk.act("Explorer", &["drag", "Part", "Model"]).unwrap();
    let asked = desk.asked().join("\n");
    let moves = asked
        .lines()
        .filter(|line| line.starts_with("mouse "))
        .collect::<Vec<_>>();
    assert_eq!(moves[..2], ["mouse 50 20 0 5 0 0", "mouse 50 20 1 2 1 0"]);
    assert_eq!(
        moves[moves.len() - 2..],
        ["mouse 50 120 1 5 0 0", "mouse 50 120 0 3 1 0"]
    );
    assert!(moves.len() > 5, "{moves:?}");

    desk.act("Explorer", &["scroll-down", "Part"]).unwrap();
    let asked = desk.asked().join("\n");
    assert!(asked.contains("\nwheel 50 20 0 0 -"), "{asked}");
}

#[test]
fn panels_that_studio_still_loads_are_waited_for() {
    let desk = desk(|_, _, _| {});
    let asked = Arc::new(AtomicU32::new(0));
    let fake = Arc::clone(&desk.fake);
    stand_in::put(desk.pid, move |request| {
        Ok(match request {
            "windows" => {
                let looks = asked.fetch_add(1, Ordering::Relaxed);
                let mut windows = fake.lock().unwrap().windows.clone();
                (looks >= 4).then(|| windows.push(window("7", "panel", "Output")));
                json!({ "coming": looks < 3, "windows": windows })
            }
            "commands" => json!([]),
            _ => json!({}),
        }
        .to_string())
    });
    let listed = plugins_result(&json!({ "all": true }), &desk.bridge).unwrap();
    assert_eq!(listed["windows"], json!(["Studio", "Output"]));
}

#[test]
fn a_picture_is_of_the_window_and_names_what_is_blank_in_it() {
    let desk = desk(|_, verb, rest| {
        if verb == "picture" {
            let (_, file) = rest.split_once('\n').unwrap();
            let file = crate::studio::headless::own_path(file).unwrap();
            crate::studio::input::write_png(&file, 30, 20, &[200; 30 * 20 * 4], None).unwrap();
        }
    });
    {
        let mut fake = desk.fake();
        fake.windows.push(window("7", "panel", "Output"));
        fake.shows.insert("7", things(&[button("Clear", 10)]));
    }
    let file = temp_dir("window-shot").join("output.png");
    let done = desk
        .sp("Output", json!({ "shot": { "file": file } }))
        .unwrap();
    assert_eq!(done["shot"], json!(file));
    let blank = "Blank in the picture, for Studio does not draw it now: System Menu";
    assert_eq!(done["note"], blank);
    let (pixels, size) = crate::system::picture::rgba(&fs::read(&file).unwrap()).unwrap();
    assert_eq!((size, pixels[0]), ((30, 20), 200));
    assert!(desk.asked()[0].starts_with("picture\n7\n"));
    // One of the whole Studio is one of the 3D view.
    let done = desk
        .sp("Studio", json!({ "look": true, "shot": {} }))
        .unwrap();
    assert!(done["shot"].is_null() && desk.asked().is_empty());
}
