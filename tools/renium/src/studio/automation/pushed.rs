//! The scripts a start has just pushed, watched while it waits: a condition
//! that one of them has to make true cannot hold once it has stopped.
use std::path::{Path, PathBuf};
use std::time::Duration;

use full_moon::ast::FunctionBody;
use full_moon::visitors::Visitor;
use serde_json::{Value, json};

use super::console::{INFINITE_YIELD, console_level, entry_with_source, script_places};
use super::{explain_missing, on_luau_parser_stack, parse_compiled_luau};
use crate::studio::bridge::{BridgeServer, BridgeTarget, request_edit_runtime};

const MAX_TROUBLES: usize = 3;
/// The consoles a watch reads: the server's and the first client's.
const SIDES: [(BridgeTarget, Option<&str>); 2] = [
    (BridgeTarget::Server, None),
    (BridgeTarget::Client, Some("1")),
];

#[derive(Clone, Default)]
pub(crate) struct PushedScripts {
    root: PathBuf,
    files: Vec<PathBuf>,
}

/// What went wrong in a pushed script, whether it cannot go on, and the parent
/// and the name of the child it waits for.
struct Trouble {
    text: String,
    ended: bool,
    awaits: Option<(String, String)>,
    side: usize,
}

/// What the consoles of a session said about pushed scripts so far.
#[derive(Default)]
pub(super) struct Watch {
    seen: [u64; 2],
    found: Vec<Trouble>,
    next_look: f64,
}

#[derive(Default)]
struct Functions(Vec<(usize, usize)>);

impl Visitor for Functions {
    fn visit_function_body(&mut self, body: &FunctionBody) {
        let (first, _) = body.parameters_parentheses().tokens();
        let line =
            |token: &full_moon::tokenizer::TokenReference| token.token().start_position().line();
        self.0.push((line(first), line(body.end_token())));
    }
}

/// Whether `line` is code the script itself runs, outside its functions.
fn runs_with_the_script(source: &str, line: usize) -> bool {
    on_luau_parser_stack(|| {
        let mut functions = Functions::default();
        functions.visit_ast(parse_compiled_luau(source).ast());
        !functions
            .0
            .iter()
            .any(|&(first, last)| first < line && line < last || first == last && line == first)
    })
    .unwrap_or(false)
}

/// The parent and the name of the child that `WaitForChild` warns about.
pub(super) fn awaited_child(message: &str) -> Option<(String, String)> {
    let call = message.strip_prefix(INFINITE_YIELD)?.trim_matches('\'');
    let (parent, name) = call.split_once(":WaitForChild(\"")?;
    Some((parent.to_string(), name.strip_suffix("\")")?.to_string()))
}

impl PushedScripts {
    pub(crate) fn new(root: &Path, paths: impl IntoIterator<Item = PathBuf>) -> Self {
        let script = |path: &PathBuf| {
            path.extension()
                .is_some_and(|extension| extension == "luau" || extension == "lua")
        };
        let files = paths.into_iter().filter(script);
        Self {
            root: root.to_path_buf(),
            files: files.filter_map(|file| file.canonicalize().ok()).collect(),
        }
    }

    fn trouble_in(&self, entry: &Value, side: usize) -> Option<Trouble> {
        let awaits = awaited_child(entry["message"].as_str()?);
        if awaits.is_none() && console_level(entry) != "error" {
            return None;
        }
        let places = script_places(entry, &self.root);
        let is_pushed = |file: &PathBuf| {
            file.canonicalize()
                .is_ok_and(|file| self.files.contains(&file))
        };
        places.iter().find(|(file, _)| is_pushed(file))?;
        let (file, line) = places.last()?;
        // Of a loop that ran out of time Studio names the innermost line alone.
        let hung = entry["message"]
            .as_str()
            .is_some_and(|message| message.starts_with("Script timeout"));
        let ended = awaits.is_none()
            && is_pushed(file)
            && (hung
                || std::fs::read_to_string(file)
                    .is_ok_and(|source| runs_with_the_script(&source, *line)));
        Some(Trouble {
            text: entry_with_source(entry, &self.root),
            ended,
            awaits,
            side,
        })
    }
}

impl Watch {
    /// Takes in what a console logged, what ended a script first.
    pub(super) fn read(&mut self, pushed: &PushedScripts, side: usize, entries: &[Value]) {
        let troubles = entries
            .iter()
            .filter_map(|entry| pushed.trouble_in(entry, side));
        for trouble in troubles {
            if self.found.iter().all(|found| found.text != trouble.text) {
                let place = if trouble.ended {
                    self.found.iter().take_while(|found| found.ended).count()
                } else {
                    self.found.len()
                };
                self.found.insert(place, trouble);
                self.found.truncate(MAX_TROUBLES);
            }
        }
    }

    pub(super) fn ended(&self) -> bool {
        self.found.first().is_some_and(|trouble| trouble.ended)
    }

    /// What went wrong so far, or what ended a script alone.
    pub(super) fn said(&self) -> Option<String> {
        let count = if self.ended() { 1 } else { self.found.len() };
        let said = self.found[..count].iter().map(|found| found.text.as_str());
        (count > 0).then(|| said.collect::<Vec<_>>().join("; "))
    }

    pub(super) fn look(&mut self, pushed: &PushedScripts, bridge: &BridgeServer, waited: f64) {
        let Some(owner) = request_edit_runtime().filter(|_| !pushed.files.is_empty()) else {
            return;
        };
        for (side, (target, player)) in SIDES.into_iter().enumerate() {
            let Some(runtime) = bridge.play_runtime_for_request(target, player, &owner) else {
                continue;
            };
            let console = bridge.call_for_runtime_with_timeout(
                "getConsoleOutput",
                json!({ "sinceSeq": self.seen[side], "fromOldest": true, "limit": 1000 }),
                target,
                &runtime,
                Some(Duration::from_secs(2)),
            );
            let Ok(console) = console else { continue };
            self.seen[side] = console["nextSeq"].as_u64().unwrap_or(self.seen[side]);
            let entries = console["entries"].as_array().map_or(&[][..], Vec::as_slice);
            self.read(pushed, side, entries);
        }
        if waited >= self.next_look && !self.ended() {
            self.look_for_awaited(bridge, waited);
        }
    }

    /// Ends the wait for a script that waits for a child nothing can add.
    fn look_for_awaited(&mut self, bridge: &BridgeServer, waited: f64) {
        for index in 0..self.found.len() {
            let Some((parent, name)) = self.found[index].awaits.clone() else {
                continue;
            };
            self.next_look = waited * 2.0;
            let (target, player) = SIDES[self.found[index].side];
            if let Some((reason, true)) =
                explain_missing(bridge, target, player, &parent, &name, waited, true)
            {
                let mut found = self.found.remove(index);
                found.text = format!("{}; {reason}", found.text);
                found.ended = true;
                self.found.insert(0, found);
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_ends_a_pushed_script_is_told_from_what_it_goes_on_after() {
        let root = crate::tests::support::temp_dir("pushed-scripts");
        let folder = root.join("src/ServerScriptService");
        std::fs::create_dir_all(&folder).unwrap();
        let source = "local coins = nil\nlocal function pay()\n\treturn coins.Amount\nend\nworkspace.ChildAdded:Connect(pay)\npay()\n";
        std::fs::write(folder.join("Bonus.server.luau"), source).unwrap();
        std::fs::write(folder.join("Shop.luau"), "return pay()\n").unwrap();
        let pushed = PushedScripts::new(
            &root,
            ["Bonus.server.luau", "Default.project.json"].map(|file| folder.join(file)),
        );
        let bonus = |line| format!("Script 'ServerScriptService.Bonus', Line {line}");
        let nil = "ServerScriptService.Bonus:3: attempt to index nil with 'Amount'";
        let from_shop = "Script 'ServerScriptService.Shop', Line 1";
        let read = |kind: &str, message: &str, stack: &str| {
            let mut watch = Watch::default();
            let entry = json!({ "type": kind, "message": message, "where": stack });
            watch.read(&pushed, 0, &[entry.clone(), entry]);
            (watch.said(), watch.ended())
        };
        let snippet = "src/ServerScriptService/Bonus.server.luau";
        let nil_said = format!("{nil} -> {snippet}:3 | return coins.Amount");
        let hung = "Script timeout: exhausted allowed execution time";
        let yields = "Infinite yield possible on 'Workspace:WaitForChild(\"Chest\")'";
        for (kind, message, stack, said, ended) in [
            ("MessageError", nil, bonus(6), Some(nil_said.clone()), true),
            (
                "MessageError",
                nil,
                String::new(),
                Some(nil_said.clone()),
                false,
            ),
            ("MessageError", nil, from_shop.into(), Some(nil_said), false),
            (
                "MessageError",
                hung,
                bonus(3),
                Some(format!("{hung} -> {snippet}:3 | return coins.Amount")),
                true,
            ),
            (
                "MessageWarning",
                yields,
                bonus(6),
                Some(format!("{yields} -> {snippet}:6 | pay()")),
                false,
            ),
            ("MessageWarning", nil, bonus(6), None, false),
            (
                "MessageError",
                "ServerScriptService.Shop:1: no",
                String::new(),
                None,
                false,
            ),
        ] {
            assert_eq!(
                read(kind, message, &stack),
                (said, ended),
                "{message} {stack}"
            );
        }
        let mut watch = Watch::default();
        let fatal =
            |message: &str| json!({ "type": "error", "message": message, "where": bonus(6) });
        watch.read(&pushed, 0, &[fatal("the cause"), fatal("what follows")]);
        assert!(watch.said().unwrap().starts_with("the cause -> "));
        let awaited = awaited_child(yields);
        assert_eq!(awaited, Some(("Workspace".into(), "Chest".into())));
    }

    #[test]
    fn a_pushed_script_that_waits_for_what_nothing_adds_ends_the_wait() {
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture, play_info};
        use crate::studio::bridge::{BRIDGE_ROLE_PLAY_SERVER, bind_request_edit_runtime};
        use tungstenite::{Message, WebSocket, protocol::Role};

        let root = crate::tests::support::temp_dir("pushed-waits");
        let folder = root.join("src/ServerScriptService");
        std::fs::create_dir_all(&folder).unwrap();
        let script = folder.join("Bonus.server.luau");
        std::fs::write(&script, "workspace:WaitForChild(\"Chest\")\n").unwrap();
        let pushed = PushedScripts::new(&root, [script]);
        let bridge = fixture();
        let _edit = connect(&bridge, 0, edit_info("edit", 1));
        let server = play_info("server", "edit", BRIDGE_ROLE_PLAY_SERVER, "", 1);
        let server = connect(&bridge, 1, server);
        let studio = std::thread::spawn(move || {
            let mut socket = WebSocket::from_raw_socket(server, Role::Client, None);
            let mut asked = Vec::new();
            while let Ok(Message::Text(text)) = socket.read() {
                let request: Value = serde_json::from_str(&text).unwrap();
                let params = &request["params"];
                let result = if request["method"] == "explainMissing" {
                    asked.push(params["asked"].clone());
                    let lasting = asked.len() == 2;
                    json!({ "answers": [{ "lasting": lasting, "reason": "no Chest yet" }] })
                } else {
                    assert_eq!(request["method"], "getConsoleOutput");
                    let warning = json!({
                        "type": "MessageWarning",
                        "message": "Infinite yield possible on 'Workspace:WaitForChild(\"Chest\")'",
                        "where": "Script 'ServerScriptService.Bonus', Line 1",
                    });
                    let heard = params["sinceSeq"] == 7;
                    let entries = if heard { json!([]) } else { json!([warning]) };
                    json!({ "nextSeq": 7, "entries": entries })
                };
                let answer = json!({ "id": request["id"], "ok": true, "result": result });
                let answer = Message::Text(answer.to_string().into());
                socket.send(answer).unwrap();
            }
            asked
        });
        let _bound = bind_request_edit_runtime("edit");
        let mut watch = Watch::default();
        let mut look = |waited: f64| {
            watch.look(&pushed, &bridge, waited);
            (watch.ended(), watch.said().unwrap())
        };
        // It may still come, so the next look waits twice as long.
        let (ended, said) = look(6.0);
        assert!(!ended && !said.contains("no Chest yet"), "{said}");
        assert!(!look(11.0).0);
        let (ended, said) = look(12.0);
        assert!(ended, "{said}");
        assert!(
            said.contains("; no Chest yet; nothing in this place is called Chest"),
            "{said}"
        );
        drop(bridge);
        let chest = json!([["Workspace", "Chest"]]);
        assert_eq!(studio.join().unwrap(), [chest.clone(), chest]);
    }
}
