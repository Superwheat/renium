//! `rbx how`, the function names `sr` takes and the line reads end with, on a
//! small project whose scripts reach each other every way games do.

use std::fs;

use super::{CaptureMode, Outcome, run_at, temp_dir};

const FILES: [(&str, &str); 9] = [
    (
        "ReplicatedStorage/Config.luau",
        "local Config = {
	Bakery = {
		LoafPrice = 12,
		Oven = { Heat = 220 },
	},
}
Config.MaxLoaves = 40
return Config
",
    ),
    (
        "ReplicatedStorage/Net.luau",
        "local Net = {}
local handlers = {}
function Net.On(name, handler)
	handlers[name] = handler
end
function Net.Send(name, ...)
	script.Channel:FireServer(name, ...)
end
return Net
",
    ),
    (
        "ReplicatedStorage/Signal.luau",
        "local Signal = {}
Signal.__index = Signal
function Signal.new()
	return setmetatable({}, Signal)
end
return Signal
",
    ),
    (
        "ServerScriptService/Bakery.luau",
        "local ReplicatedStorage = game:GetService(\"ReplicatedStorage\")
local Config = require(ReplicatedStorage.Config)
local Signal = require(ReplicatedStorage.Signal)
local Stock = require(\"./Stock\")
local Bakery = { Baked = Signal.new() }
Bakery.__index = Bakery
function Bakery.new()
	return setmetatable({ loaves = 0 }, Bakery)
end
function Bakery:Bake(count)
	local heat = Config.Bakery.Oven.Heat
	self:Store(math.min(count, Config.MaxLoaves))
	Bakery.Baked:Fire(heat)
	return heat
end
function Bakery:Store(count)
	self.loaves += count
	Stock.Add(\"Loaf\", count)
end
return Bakery
",
    ),
    (
        "ServerScriptService/Stock.luau",
        "local Stock = {}
local counts = {}
function Stock.Add(name, count)
	counts[name] = (counts[name] or 0) + count
end
return Stock
",
    ),
    (
        "ServerScriptService/Main.server.luau",
        "local Storage = game:GetService(\"ReplicatedStorage\")
local Bakery = require(script.Parent.Bakery)
local Net = require(Storage.Net)
local order = Storage.Remotes:WaitForChild(\"OrderLoaf\")
local shop = Bakery.new()
local orders = {}
function orders.Loaf(count)
	return shop:Bake(count)
end
order.OnServerEvent:Connect(function(player, kind, count)
	orders[kind](count)
end)
Bakery.Baked:Connect(function(heat)
	print(heat)
end)
Net.On(\"Tip\", function(player, coins)
	print(player, coins)
end)
shared.Close = function(reason)
	print(reason)
end
",
    ),
    (
        "ServerScriptService/Admin.server.luau",
        "task.wait(60)
shared.Close(\"night\")
",
    ),
    (
        "ServerScriptService/Loader.luau",
        "local loaded = {}
for _, module in script.Parent:GetChildren() do
	if module:IsA(\"ModuleScript\") and module ~= script then
		loaded[module.Name] = require(module)
	end
end
return loaded
",
    ),
    (
        "StarterPlayer/StarterPlayerScripts/Order.client.luau",
        "local Storage = game:GetService(\"ReplicatedStorage\")
local Net = require(Storage.Net)
local orderLoaf = Storage.Remotes:WaitForChild(\"OrderLoaf\")
local function orderLoaves(count)
	orderLoaf:FireServer(\"Loaf\", count)
	Net.Send(\"Tip\", 1)
end
orderLoaves(2)
",
    ),
];

struct Project(std::path::PathBuf);

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Project {
    fn new(tag: &str, more: &[(&str, &str)]) -> Self {
        let root = temp_dir(tag);
        fs::write(root.join("renium.project.jsonc"), "{\"schemaVersion\":1}").unwrap();
        for (name, text) in FILES.iter().chain(more) {
            let file = root.join("src").join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        Self(root)
    }

    fn run(&self, args: &[&str]) -> Outcome {
        let project = self.0.join("renium.project.jsonc");
        let project = ["--project", project.to_str().unwrap()];
        run_at(&self.0, CaptureMode::Text, &[&project, args].concat())
    }

    #[track_caller]
    fn text(&self, args: &[&str]) -> String {
        let ran = self.run(args);
        assert_eq!(ran.error, None);
        ran.stdout
    }
}

#[test]
fn a_function_comes_with_what_it_uses_and_who_uses_it() {
    let project = Project::new("how-function", &[]);
    let expected = "src/ServerScriptService/Bakery.luau
10-15 Bakery:Bake
function Bakery:Bake(count)
	local heat = Config.Bakery.Oven.Heat
	self:Store(math.min(count, Config.MaxLoaves))
	Bakery.Baked:Fire(heat)
	return heat
end
reads:
Config:4: Oven = { Heat = 220 },
Config:7: Config.MaxLoaves = 40
called by:
Main:Loaf 8: return shop:Bake(count)
other end:
src/ServerScriptService/Main.server.luau
13-15 Bakery.Baked:Connect
Bakery.Baked:Connect(function(heat)
	print(heat)
end)
calls:
src/ServerScriptService/Bakery.luau
16-19 Bakery:Store
function Bakery:Store(count)
	self.loaves += count
	Stock.Add(\"Loaf\", count)
end
";
    for target in ["Bake", "Bakery:Bake", "Bakery.Bake", "Bakery:12"] {
        assert_eq!(project.text(&["how", target]), expected, "{target}");
    }
}

#[test]
fn a_remote_leads_to_its_other_end_directly_and_through_a_module() {
    let project = Project::new("how-remote", &[]);
    let client = project.text(&["how", "orderLoaves"]);
    let ends = client.split_once("other end:\n").unwrap().1;
    assert!(
        ends.starts_with(
            "src/ServerScriptService/Main.server.luau
10-12 order.OnServerEvent:Connect
order.OnServerEvent:Connect(function(player, kind, count)
	orders[kind](count)
end)
src/ServerScriptService/Main.server.luau
16-18 Net.On
"
        ),
        "{client}"
    );
    let server = project.text(&["how", "Main:10"]);
    let ends = server.split_once("other end:\n").unwrap().1;
    assert!(ends.contains("4-7 orderLoaves\n"), "{server}");

    let remote = project.text(&["how", "OrderLoaf"]);
    for part in [
        "10-12 order.OnServerEvent:Connect\n",
        "4-7 orderLoaves\n",
        "orderLoaf:FireServer(\"Loaf\", count)\n",
    ] {
        assert_eq!(remote.matches(part).count(), 1, "{remote}");
    }
}

#[test]
fn callers_through_a_table_or_shared_are_found_and_marked() {
    let project = Project::new(
        "how-callers",
        &[(
            "ServerScriptService/Night.server.luau",
            "local modules = require(script.Parent.Loader)
modules.Stock.Add(\"Bun\", 1)
local function serve(bakery)
	bakery:Bake(3)
end
",
        )],
    );
    let stored = project.text(&["how", "Main:Loaf"]);
    assert!(
        stored.contains("called by:\nMain:11: orders[kind](count)  (not certain)\n"),
        "{stored}"
    );
    let method = project.text(&["how", "Bake"]);
    assert!(
        method.contains(
            "called by:
Main:Loaf 8: return shop:Bake(count)
Night:serve 4: bakery:Bake(3)  (not certain)
"
        ),
        "{method}"
    );
    let global = project.text(&["how", "Close"]);
    assert!(
        global.contains("called by:\nAdmin:2: shared.Close(\"night\")\n"),
        "{global}"
    );
    let loaded = project.text(&["how", "Stock.Add"]);
    assert!(
        loaded.contains(
            "called by:
Bakery:Store 18: Stock.Add(\"Loaf\", count)
Night:2: modules.Stock.Add(\"Bun\", 1)  (not certain)
"
        ),
        "{loaded}"
    );
}

#[test]
fn a_function_longer_than_the_reply_names_the_call_for_its_rest() {
    let steps = (1..=300).map(|step| format!("\tprint(\"step {step}\")\n"));
    let long = format!(
        "local function bakeAll()\n{}\tprint(orderLoaves)\nend\nbakeAll()\n",
        steps.collect::<String>()
    );
    let project = Project::new(
        "how-long",
        &[("ServerScriptService/Long.server.luau", &long)],
    );
    let short = project.text(&["how", "bakeAll"]);
    let last = short.lines().nth(1).unwrap();
    let last = last.trim_start_matches("1-").trim_end_matches(" bakeAll");
    let rest = format!(
        "also in:\nLong:{}-303\n",
        last.parse::<usize>().unwrap() + 1
    );
    assert!(
        short.contains("called by:\nLong:304: bakeAll()\n"),
        "{short}"
    );
    assert!(short.ends_with(&rest), "{short}");
    assert!(short.len() < 1_500 * 9 / 2, "{}", short.len());

    let whole = project.text(&["how", "bakeAll", "--more"]);
    assert!(whole.contains("1-303 bakeAll\n") && !whole.contains("also in"));
    let around = project.text(&["how", "Long:290"]);
    assert!(around.contains("\n270-303 bakeAll\n"), "{around}");
}

#[test]
fn what_no_script_holds_is_said() {
    let project = Project::new("how-missing", &[]);
    assert_eq!(
        project.run(&["how", "Croissant"]).err(),
        "No script of the project holds Croissant"
    );
    assert_eq!(project.run(&["how", "Stock:90"]).err(), "Stock has 6 lines");
    let some = project.text(&["how", "Bakery.new", "Croissant"]);
    assert!(
        some.contains("7-9 Bakery.new\n")
            && some.ends_with("No script of the project holds Croissant\n"),
        "{some}"
    );
    let script = project.text(&["how", "Stock"]);
    assert!(script.contains("function Stock.Add(name, count)"));
    assert!(script.ends_with("used by: Bakery\n"), "{script}");
}

#[test]
fn a_read_names_the_functions_of_other_scripts_it_calls() {
    let project = Project::new("how-read", &[]);
    let read = project.text(&["sr", "Bakery:Bake,Store"]);
    assert_eq!(
        read,
        project.text(&["sr", "Bakery", "--fn", "Bake", "--fn", "Store"])
    );
    assert!(read.ends_with("end\nuses Stock:Add\n"), "{read}");
    let found = project.text(&["sg", "self.loaves", "--body"]);
    assert!(found.ends_with("end\nuses Stock:Add\n"), "{found}");
    for shown in [
        &["sr", "Bakery:Store", "Stock:Add"][..],
        &["sr", "Bakery:Bake"],
        &["sg", "self.loaves"],
    ] {
        let read = project.text(shown);
        assert!(!read.contains("uses "), "{read}");
    }
    let file = project.0.join("src/ServerScriptService/Bakery.luau");
    let file = file.to_str().unwrap();
    let absolute = project.text(&["sr", &format!("{file}:Store")]);
    assert!(
        absolute.starts_with("16-19/20 Bakery:Store\n"),
        "{absolute}"
    );
    assert!(
        project
            .text(&["sr", &format!("{file}:16-19")])
            .starts_with("16-19/20\n")
    );
}
