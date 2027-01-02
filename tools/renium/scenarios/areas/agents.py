"""What an agent uses beside single commands: the MCP tool with batches, kept checks, whole tests in one call,
edits that go straight into Studio, Studio's plugins, `rbx serve` and the Creator Store (matrix/files.md, MCP
and TOOL rows)."""

from __future__ import annotations

import json
import os
import queue
import re
import signal
import subprocess
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from areas.lifecycle import NO_WINDOW, _env, _kill_tree, _run
from areas.looks import _size
from run import HEADLESS, RBX, Context, Scenario

MAIN = "src/ServerScriptService/Main.server.luau"
UTIL = "src/ReplicatedStorage/Shared/Util.luau"


class Server:
    """`rbx mcp` as an agent's program starts it: one JSON message a line on its pipes."""

    def __init__(self, ctx: Context, cwd: Path | None = None):
        self.ctx = ctx
        env = dict(os.environ, RENIUM_PLACE=str(ctx.root / ctx.place))
        self.process = subprocess.Popen([RBX, "mcp"], cwd=cwd or ctx.root, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, encoding="utf-8")
        self.lines: queue.Queue = queue.Queue()
        threading.Thread(target=lambda: [self.lines.put(line) for line in self.process.stdout], daemon=True).start()
        self.last = 0

    def ask(self, method: str, params: dict, timeout: float = 120) -> dict:
        self.last += 1
        self._send({"jsonrpc": "2.0", "id": self.last, "method": method, "params": params})
        deadline = time.monotonic() + timeout
        while True:
            try:
                answer = json.loads(self.lines.get(timeout=max(0.1, deadline - time.monotonic())))
            except queue.Empty:
                self.ctx.expect(False, f"mcp gave no answer to {method} within {timeout:.0f} s")
            if answer.get("id") == self.last:
                self.ctx.log.append(f"mcp {method} {json.dumps(params)[:500]}\n{json.dumps(answer)[:1500]}")
                return answer

    def _send(self, message: dict):
        self.process.stdin.write(json.dumps(message) + "\n")
        self.process.stdin.flush()

    def __enter__(self):
        self.about = self.ask("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "row", "version": "1"}})
        self._send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        return self

    def __exit__(self, *_):
        self.process.stdin.close()
        try:
            self.process.wait(timeout=20)
        except subprocess.TimeoutExpired:
            self.process.kill()
            raise

    def run(self, run: str | None = None, **arguments) -> tuple[bool, str, list]:
        """Whether all steps went well, what the answer says, and its other parts, such as pictures."""
        if run is not None:
            arguments["run"] = run
        result = self.ask("tools/call", {"name": "rbx", "arguments": arguments})["result"]
        parts = result.get("content") or []
        return not result.get("isError"), "\n".join(part["text"] for part in parts if part.get("type") == "text"), [part for part in parts if part.get("type") != "text"]


# ---------------------------------------------------------------- A. the MCP tool


def tool_answers_a_client(ctx: Context):
    """MCP-001: the server introduces itself, offers its one tool, runs a batch in the project it is started in
    or in the one `cwd` names, says what is wrong with a call, and ends when its client does."""
    with Server(ctx) as server:
        ctx.expect(server.about["result"]["serverInfo"]["name"] == "renium", f"initialize: {server.about}")
        tools = server.ask("tools/list", {})["result"]["tools"]
        ctx.expect([tool["name"] for tool in tools] == ["rbx"], f"tools: {[tool['name'] for tool in tools]}")
        fine, said, _ = server.run("tr Workspace\nsr Main")
        ctx.expect(fine and "Props" in said and 'print("main")' in said, f"a batch: {said}")
        fine, said, _ = server.run("bg Workspace Props.Sign Value", outputMode="json")
        ctx.expect(fine and '"hello"' in said, f"json: {said}")
        fine, said, _ = server.run("nonsense")
        ctx.expect(not fine and "nonsense" in said, f"an unknown command: {said}")
        fine, said, _ = server.run("tr", cwd=str(ctx.root / "nowhere"))
        ctx.expect(not fine and "nowhere" in said, f"a folder that is not there: {said}")
        refused = server.ask("tools/call", {"name": "rbx", "arguments": {}})
        ctx.expect("run" in json.dumps(refused.get("error") or refused.get("result")), f"a call without run: {refused}")
    ctx.expect(server.process.returncode == 0, f"the server ends with its client: {server.process.returncode}")


def batch_goes_on_after_a_correction(ctx: Context):
    """MCP-002: text below a command goes in as it is; after a failed edit the reads still run, and resume runs
    the corrected step."""
    with Server(ctx) as server:
        fine, said, _ = server.run(
            "se src/ServerScriptService/Pay.server.luau --new --no-push <<'EOF'\nprint(\"paid $1 'twice'\")\n\treturn nil\nEOF\n"
            "bs Workspace Props.Nope -p Value --str wrong\nsr Pay"
        )
        ctx.expect(ctx.read("src/ServerScriptService/Pay.server.luau") == "print(\"paid $1 'twice'\")\n\treturn nil\n", "the text as it was given")
        ctx.expect(not fine and "step 2 failed" in said and "paid $1" in said, f"after a failed edit: {said}")
        token = re.search(r"batch_\w+", said)
        ctx.expect(token is not None, f"no token to go on with: {said}")
        fine, said, _ = server.run("bs Workspace Props.Sign -p Value --str right", resume=token.group(0))
        ctx.expect(fine, f"resumed: {said}")
    ctx.expect(ctx.rbx("bg", "Workspace", "Props.Sign", "Value").json == "right", "the corrected edit")


def tool_registers_itself(ctx: Context):
    """MCP-003: mcp --install adds the server to each agent that is there and keeps what they had, --uninstall
    takes only it away."""
    home = ctx.root / "home"
    (home / ".codex").mkdir(parents=True)
    (home / ".cursor").mkdir()
    (home / ".claude").mkdir()
    (home / ".claude.json").write_text('{"mcpServers":{"other":{"command":"x"}},"theme":"dark"}', encoding="utf-8")
    for key, value in {"HOME": home, "USERPROFILE": home, "APPDATA": home / "AppData" / "Roaming", "XDG_CONFIG_HOME": home / ".config"}.items():
        os.environ[key] = str(value)
    held = lambda: json.loads((home / ".claude.json").read_text(encoding="utf-8"))
    ctx.rbx("mcp", "--install", timeout=60)
    ctx.expect(held()["mcpServers"].get("renium", {}).get("args") == ["mcp"] and "other" in held()["mcpServers"] and held()["theme"] == "dark", f"installed: {held()}")
    ctx.expect_in("renium", (home / ".codex" / "config.toml").read_text(encoding="utf-8"), "Codex")
    ctx.expect_in("renium", (home / ".cursor" / "mcp.json").read_text(encoding="utf-8"), "Cursor")
    ctx.rbx("mcp", "--uninstall", timeout=60)
    ctx.expect(held() == {"mcpServers": {"other": {"command": "x"}}, "theme": "dark"}, f"taken away: {held()}")
    ctx.expect("renium" not in (home / ".codex" / "config.toml").read_text(encoding="utf-8"), "Codex, taken away")


def pictures_in_the_answer(ctx: Context):
    """MCP-004: a picture comes back inside the answer, or as a path when images is none; an edit and the look at
    it in Studio go in one call."""
    ctx.open_studio()
    with Server(ctx) as server:
        fine, said, more = server.run("bs Workspace Props.Crate[1] -p Transparency --num 0.5 --push\nl 'return workspace.Props.Crate.Transparency'\nsc --look-at Workspace.Props")
        ctx.expect(fine and "0.5" in said, f"edit and look: {said}")
        ctx.expect([part.get("type") for part in more] == ["image"] and len(more[0].get("data") or "") > 1000, f"the picture: {[str(part)[:80] for part in more]}")
        fine, said, more = server.run("sc --look-at Workspace.Props", images="none")
        ctx.expect(fine and not more and ".png" in said, f"images none: {said}")


# ---------------------------------------------------------------- B. checks and tests


def kept_checks(ctx: Context):
    """TOOL-001: do --keep keeps commands as a check once they pass; do NAME says that nothing changed, then
    names what did after the game was changed, and --accept takes that as right. With other scripts of a trial only
    their own differences are named."""
    ctx.open_studio()
    ctx.write(UTIL, "return { price = function(n) return n * 5 end }\n")
    ctx.rbx("ps", "--yes", timeout=120)
    steps = "l --edit 'return require(game.ReplicatedStorage.Shared.Util).price(3)'\n"
    ctx.rbx("do", "--keep", "price: three cost fifteen", stdin=steps, timeout=300)
    ctx.expect_in("15", ctx.read("RENIUM/checks/price.txt"), "the kept answer")
    listed = ctx.rbx("do", json_mode=False, timeout=60).stdout
    ctx.expect("price" in listed and "three cost fifteen" in listed, f"do lists it: {listed}")
    ctx.rbx("do", "price", timeout=300)
    ctx.write(UTIL, "return { price = function(n) return n * 6 end }\n")
    ctx.rbx("ps", "--yes", timeout=120)
    changed = ctx.rbx("do", "price", ok=None, json_mode=False, timeout=300)
    told = changed.stdout + changed.stderr
    ctx.expect(changed.code != 0 and "18" in told and "15" in told, f"the change is named: {told[:600]}")
    ctx.rbx("do", "price", "--accept", timeout=300)
    ctx.rbx("do", "price", timeout=300)

    steps = "play -s\nl --server 'return require(game.ReplicatedStorage.Shared.Util).price(3)'\nplay -x\n"
    ctx.rbx("do", "--keep", "sold: three cost eighteen in Play", stdin=steps, timeout=300)
    other = ctx.root.parent / f"{ctx.root.name}-trial.luau"
    other.write_text("return { price = function(n) return n * 7 end }\n", encoding="utf-8")
    try:
        tried = ctx.rbx("do", "sold", "--with", f"{UTIL}={other}", ok=None, json_mode=False, timeout=300)
    finally:
        other.unlink()
    told = tried.stdout + tried.stderr
    ctx.expect(tried.code != 0 and "21" in told, f"the trial's answer is named: {told[:600]}")
    ctx.expect("Changed since" not in told and "--accept" not in told, f"a trial changed nothing of the project: {told[:900]}")


def kept_checks_stay_true(ctx: Context):
    """TOOL-014: a number that is a little different every time gets a range that is still compared; ps, se and
    ck name the kept checks that use a function no script has any more, and ck --types a call that no longer
    fits."""
    ctx.open_studio()
    ctx.write(UTIL, "return { base = 10, price = function(n) return n * 5 end }\n")
    ctx.rbx("ps", "--yes", timeout=120)
    steps = "l --edit 'return require(game.ReplicatedStorage.Shared.Util).base * 1000 + os.clock() * 7 % 1 * 10'\n"
    ctx.rbx("do", "--keep", "near: always about ten thousand", stdin=steps, timeout=300)
    first = ctx.rbx("do", "near", ok=None, json_mode=False, timeout=300)
    kept = ctx.read("RENIUM/checks/near.txt")
    ctx.expect(first.code == 0 and ".." in kept and "<varies>" not in kept, f"a range in the check: {kept}\n{first.stdout}{first.stderr}")
    ctx.rbx("do", "near", timeout=300)
    ctx.write(UTIL, "return { base = 14, price = function(n) return n * 5 end }\n")
    ctx.rbx("ps", "--yes", timeout=120)
    changed = ctx.rbx("do", "near", ok=None, json_mode=False, timeout=300)
    told = changed.stdout + changed.stderr
    ctx.expect(changed.code != 0 and "1400" in told, f"out of the range: {told[:600]}")

    ctx.rbx("do", "--keep", "price: three cost fifteen", stdin="l --edit 'local Util = require(game.ReplicatedStorage.Shared.Util) return Util.price(3)'\n", timeout=300)
    ctx.expect(not ctx.rbx("ck", timeout=120).get("brokenChecks"), "nothing broken yet")
    ctx.write(UTIL, "--!strict\nreturn { base = 14, price = function(n: number, kind: string) return n * #kind end }\n")
    typed = ctx.rbx("ck", "--types", ok=None, timeout=180)
    ctx.expect_in("price.txt", json.dumps(typed.get("brokenChecks")), f"ck --types: {str(typed.json)[:600]}")
    gone = ctx.rbx("se", "ReplicatedStorage.Shared.Util", "price = function", "cost = function", ok=None, timeout=120)
    ctx.expect_in("price.txt", json.dumps(gone.get("brokenChecks")), f"se: {str(gone.json)[:600]}")
    for command in (("ck",), ("ps", UTIL, "--yes")):
        answer = ctx.rbx(*command, ok=None, timeout=120)
        ctx.expect_in("price.txt", json.dumps(answer.get("brokenChecks")), f"{command[0]}: {str(answer.json)[:600]}")
    ctx.expect_in("price.txt", ctx.rbx("sg", "Util.price", json_mode=False, timeout=60).stdout, "sg searches the checks")


def turns_in_one_studio(ctx: Context):
    """TOOL-013: agents get Studio in the order in which they asked; in a turn other agents are told whose it is and
    may still read files; -x and the end of `-- COMMAND` give Studio to the next one."""
    ctx.open_studio()
    names = ("doors", "lamps", "roofs")
    try:
        ctx.expect(ctx.rbx("turn", timeout=60).get("free") is True, "nobody has Studio at first")
        ctx.rbx("turn", "doors", "5", "fit the doors", timeout=60)
        ctx.expect(ctx.rbx("l", "--turn", "doors", "return 7", timeout=60).get("results") == [7], "a command of the turn")
        agent = _env(ctx, CLAUDECODE="1")
        refused = _run(ctx, "l", "-w", "1", "return 1", env=agent, ok=False, timeout=60)
        ctx.expect("doors" in refused.error and "fit the doors" in refused.error, f"whose turn it is: {refused.error}")
        _run(ctx, "sg", "print", env=agent, timeout=60)

        waiting = {}
        for name in names[1:]:
            pool = ThreadPoolExecutor(max_workers=1)
            waiting[name] = pool.submit(ctx.rbx, "turn", name, "5", "see the " + name, "-w", "60", timeout=90)
            pool.shutdown(wait=False)
            deadline = time.monotonic() + 15
            while name not in json.dumps(ctx.rbx("turn", timeout=60).get("next") or []):
                ctx.expect(time.monotonic() < deadline, f"{name} is not in line")
                time.sleep(0.2)
        shown = ctx.rbx("turn", timeout=60)
        line = shown.get("next") or [""]
        ctx.expect(shown.get("name") == "doors" and len(line) == 2 and "lamps" in line[0] and "roofs" in line[1], f"the line: {shown.json}")

        ctx.rbx("turn", "doors", "-x", timeout=60)
        waiting["lamps"].result(timeout=60)
        ctx.expect(not waiting["roofs"].done(), "the last one still waits")
        ended = ctx.rbx("l", "--turn", "doors", "return 1", ok=False, timeout=60)
        ctx.expect_in("ended", ended.error, "a turn that was given back")
        ctx.rbx("turn", "lamps", "-x", timeout=60)
        waiting["roofs"].result(timeout=60)
        ctx.rbx("turn", "roofs", "-x", timeout=60)

        ran = ctx.rbx("turn", "doors", "5", "one script", "--", RBX, "l", "return 'in the turn'", ok=None, json_mode=False, timeout=90)
        ctx.expect(ran.code == 0 and "in the turn" in ran.stdout, f"turn -- COMMAND: {ran.stdout}{ran.stderr}")
        ctx.expect(ctx.rbx("turn", timeout=60).get("free") is True, "Studio is free after the command")
        ctx.expect(ctx.rbx("l", "return 1", timeout=60).get("results") == [1], "a command without a turn")
        ctx.expect(_run(ctx, "l", "return 1", env=agent, timeout=60).get("results") == [1], "an agent's command without a turn")
    finally:
        for name in names:
            ctx.rbx("turn", name, "-x", ok=None, timeout=60)


def test_in_one_call(ctx: Context):
    """TOOL-002: test --push sends an edit, starts Play, waits, answers and ends the session; an error in the
    game is told with its script and line."""
    ctx.open_studio()
    ctx.write(MAIN, "task.wait(0.2)\nworkspace:SetAttribute('Ready', 7)\n")
    done = ctx.rbx("test", "--push", MAIN, "--until", "workspace:GetAttribute('Ready')", "--result", "return workspace:GetAttribute('Ready') * 2", timeout=300)
    ctx.expect("14" in json.dumps(done.json), f"the result: {str(done.json)[:600]}")
    ctx.expect(ctx.rbx("status", ok=None, timeout=60).get("playState") != "playing", "the session is over")
    ctx.write(MAIN, "local shop = nil\nprint(shop.items)\n")
    broken = ctx.rbx("test", "--push", MAIN, "--result", "return 1", ok=None, timeout=300)
    told = broken.stdout + broken.stderr
    ctx.expect("nil with 'items'" in told and "Main" in told and "2" in told, f"the game's error: {told[:600]}")


# ---------------------------------------------------------------- C. straight into Studio


def edits_go_straight_into_studio(ctx: Context):
    """TOOL-003: se, cp, bim and br with --push change files and Studio in one call and leave nothing to push."""
    ctx.open_studio()
    ctx.rbx("se", "Main", 'print("main")', 'print("edited")', timeout=120)
    ctx.expect_in("edited", ctx.luau("return game.ServerScriptService.Main.Source"), "se")
    ctx.rbx("cp", "Workspace.Props.Sign", "ReplicatedStorage", "--push", timeout=120)
    ctx.expect(ctx.luau("return game.ReplicatedStorage.Sign.Value") == "hello", "cp --push")
    ctx.rbx("bem", "Workspace", "Props", "-o", "props.rbxm", timeout=60)
    ctx.rbx("bim", "ServerStorage", "--model", "props.rbxm", "--push", timeout=120)
    ctx.expect(ctx.luau("return #game.ServerStorage.Props:GetChildren()") == 3, "bim --push")
    ctx.rbx("br", "ServerStorage", "Props", "--push", timeout=120)
    ctx.expect(ctx.luau("return game.ServerStorage:FindFirstChild('Props') == nil") is True, "br --push")
    same = ctx.rbx("cmp", "studio", timeout=120)
    ctx.expect(not same.get("differences"), f"files and Studio agree: {str(same.json)[:500]}")


def place_is_saved_where_it_is(ctx: Context):
    """TOOL-004: save writes the open place into its file and Studio stays open."""
    ctx.open_studio()
    ctx.luau("Instance.new('Folder', workspace).Name = 'SavedHere' return true")
    ctx.rbx("save", timeout=120)
    ctx.expect("SavedHere" in ctx.rbx("v", str(ctx.root / ctx.place), "Workspace", json_mode=False, timeout=60).stdout, "the file has it")
    ctx.expect(ctx.luau("return workspace.SavedHere ~= nil") is True, "Studio is still there")


def frame_rate_mode(ctx: Context):
    """TOOL-005: fps unlock holds for this Studio until default takes it back, and what goes on for it keeps no
    file of the command open."""
    ctx.open_studio()
    if HEADLESS:
        ctx.expect("full rate" in str(ctx.rbx("fps", "status", timeout=60).get("note")), "fps status without a window")
        return
    try:
        ctx.rbx("fps", "unlock", timeout=60)
        said = ctx.root / "fps.txt"
        with said.open("wb") as out:
            subprocess.run([RBX, "fps", "unlock"], cwd=ctx.root, env=dict(os.environ, RENIUM_PLACE=str(ctx.root / ctx.place)), stdout=out, stderr=out, timeout=60)
        said.unlink()
        ctx.expect_in("unlock", json.dumps(ctx.rbx("fps", "status", timeout=60).json).lower(), "fps status")
    finally:
        ctx.rbx("fps", "default", ok=None, timeout=60)
    ctx.expect_in("default", json.dumps(ctx.rbx("fps", "status", timeout=60).json).lower(), "fps status after default")


def plugins_of_studio(ctx: Context):
    """TOOL-006: sp lists what the plugins show and names what it knows when a button is not there."""
    ctx.open_studio()
    listed = ctx.rbx("sp", timeout=120)
    ctx.log.append(f"sp: {str(listed.json)[:1500]}")
    ctx.expect("Renium" in json.dumps(listed.json), f"Renium's own button: {str(listed.json)[:500]}")
    missing = ctx.rbx("sp", "No Such Button", ok=False, timeout=120)
    ctx.expect_in("No Such Button", missing.error, "a button that is not there")


def windows_of_studio(ctx: Context):
    """TOOL-015: sp reads and uses Studio's own panels, commands and dialogs, and shows what came of it."""
    ctx.open_studio()
    if HEADLESS:
        ctx.expect(ctx.rbx("sp", "--all", timeout=120).get("windows") is None, "a Studio without a window has none")
        return

    def shows(*args: str) -> str:
        return json.dumps(ctx.rbx("sp", *args, timeout=120).json)

    listed = ctx.rbx("sp", "--all", timeout=120)
    ctx.expect("Explorer" in listed.get("windows") and "Beta Features" in listed.get("commands"), str(listed.json)[-1500:])
    ctx.expect_in("Workspace [button]", shows("Explorer", "look"), "the Explorer")
    ctx.luau("local part = Instance.new('Part', workspace) part.Name = 'Wall' game.Selection:Set({ part }) return true")
    ctx.rbx("sp", "Properties", "wait-for", "Name.Value", "5s", timeout=120)
    ctx.expect_in("Name.Value [item", shows("Properties", "look", "--all"), "the properties of a part")
    ctx.rbx("sp", "Properties", "click", "Name.Value", "text", "Fence", "key", "Return", timeout=120)
    ctx.expect(ctx.luau("return workspace:FindFirstChild('Fence') ~= nil") is True, "the name typed into the panel")
    ctx.rbx("sp", "Properties", "click", "Material.Value", timeout=120)
    ctx.rbx("sp", "Properties", "click", "Massless.Value", timeout=120)
    ctx.expect(ctx.luau("return workspace.Fence.Massless and workspace.Fence.Material.Name") == "Plastic", "a value further down, past an open list")
    for text in ("Fence", "Base", ""):
        ctx.expect_in(json.dumps(f'TextBox [box] "{text}"')[1:-1], shows("Explorer", "click", "TextBox", "text", text, "--all"), "text takes the place of what the box says")
    picture = ctx.root.parent / f"{ctx.root.name}-explorer.png"
    ctx.rbx("sp", "Studio", "look", "--shot", str(picture), timeout=120)
    window = _size(picture)
    ctx.rbx("sc", "-o", str(picture), timeout=120)
    ctx.expect(window == _size(picture), "of Studio itself only the 3D view")
    for name in ("Twice", "Again", "Thrice"):
        ctx.luau(f"Instance.new('Script', workspace).Name = '{name}' return true")
        ctx.rbx("sp", "Explorer", "wait-for", name, "5s", timeout=120)
        ctx.rbx("sp", "Explorer", "click", "TextBox", "text", name, "click", name, "click", name, timeout=120)
        ctx.expect(ctx.luau(f"return game:GetService('ScriptEditorService'):FindScriptDocument(workspace.{name}) ~= nil") is True, "a double click right after the search opens the script")
        ctx.rbx("sp", "Explorer", "click", "TextBox", "text", "", timeout=120)
    for arrow, item in (("GUI", "ScreenGui"), ("Part", "Block"), ("Geometric", "Collisions")):
        ctx.expect_in(f"{item} [button]", shows(f"{arrow}.ArrowButton"), "the menu of a button")
    ctx.expect(ctx.rbx("sp", "Cancel", timeout=120).get("closed") is True, "the last menu closed")
    for panel in ("Explorer", "Properties"):
        ctx.expect_in("Properties [menu item, on]", shows(panel, "right-click", "60,10"), "the menu of a panel's title")
        ctx.expect(ctx.rbx("sp", "Cancel", timeout=120).get("closed") is True, "that menu closed")
    ctx.expect_in("No menu and no dialog is open", ctx.rbx("sp", "Cancel", ok=False, timeout=120).error, "nothing else closes")
    ctx.rbx("sp", "Explorer", "look", "--shot", str(picture), timeout=120)
    ctx.expect(picture.stat().st_size > 2000, "a picture of the Explorer")
    picture.unlink()
    opened = shows("Beta Features")
    ctx.expect_in("Save [button]", opened, "the dialog")
    ctx.rbx("sp", "Cancel", timeout=120)
    ctx.expect("Beta Features" not in ctx.rbx("sp", "--all", timeout=120).get("windows"), "the dialog closed")
    missing = ctx.rbx("sp", "Explorer", "click", "No Such Row", ok=False, timeout=120)
    ctx.expect_in("Workspace", missing.error, "what the panel has instead")


def serve_while_it_runs(ctx: Context):
    """TOOL-007: serve keeps files and Studio in sync both ways while it runs, says when somebody turns Live Sync off and
    how it goes on, goes on by itself in the next Studio, and Ctrl+C ends it."""
    ctx.open_studio()
    env = dict(os.environ, RENIUM_PLACE=str(ctx.root / ctx.place))
    own_group = {"creationflags": subprocess.CREATE_NEW_PROCESS_GROUP | NO_WINDOW} if os.name == "nt" else {"start_new_session": True, "preexec_fn": lambda: signal.signal(signal.SIGINT, signal.SIG_DFL)}
    log = open(ctx.root.parent / f"{ctx.root.name}-serve.log", "w+", encoding="utf-8")
    process = subprocess.Popen([RBX, "serve"], cwd=ctx.root, env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT, **own_group)

    def until(check, what: str, seconds: float = 60):
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            if check():
                return
            time.sleep(0.5)
        log.seek(0)
        ctx.expect(False, f"{what}; serve said: {log.read()[-600:]}")

    try:
        until(lambda: ctx.rbx("lst", ok=None, timeout=60).pointer("/daemon/running") is True, "serve did not begin")
        ctx.write(MAIN, 'print("served")\n')
        until(lambda: "served" in ctx.luau("return game.ServerScriptService.Main.Source"), "the file's edit did not reach Studio")
        ctx.luau("workspace.Props.Sign.Value = 'from Studio' return true")
        until(lambda: ctx.rbx("bg", "Workspace", "Props.Sign", "Value", ok=None).json == "from Studio", "Studio's edit did not reach the files")
        ctx.rbx("lof", timeout=60)

        def said() -> str:  # not through `log`, whose place in the file serve shares
            return Path(log.name).read_text(encoding="utf-8")
        until(lambda: "Live Sync was turned off" in said(), "serve does not say that Live Sync was turned off")
        ctx.expect_in("rbx lon", said(), "serve says how it goes on")
        ctx.rbx("lon", "--wait", "60", timeout=200)
        ctx.write(MAIN, 'print("on again")\n')
        until(lambda: "on again" in ctx.luau("return game.ServerScriptService.Main.Source"), "no edit reached Studio once it was on again")
        ctx.rbx("sx", "--terminate", timeout=120)
        until(lambda: "Waiting for Studio" in said(), "serve does not wait for the next Studio")
        ctx.open_studio()
        ctx.write(MAIN, 'print("started anew")\n')
        until(lambda: "started anew" in ctx.luau("return game.ServerScriptService.Main.Source"), "no edit reached the next Studio")
        ctx.expect(said().count("was turned off") == 1, f"only `lof` turned it off: {said()}")
        ctx.expect(process.poll() is None, "serve still runs")
        if os.name == "nt":  # no key reaches a program that has no console
            return
        os.killpg(process.pid, signal.SIGINT)  # as a terminal does
        process.wait(timeout=30)
        until(lambda: ctx.rbx("lst", ok=None, timeout=60).pointer("/daemon/running") is not True, "Live Sync went on after serve ended", 30)
    finally:
        if process.poll() is None:
            _kill_tree(process)
            ctx.rbx("lof", ok=None, timeout=60)
        log.close()


# ---------------------------------------------------------------- D. the Creator Store


def store_asset_into_the_place(ctx: Context):
    """TOOL-008: as finds models in the Creator Store, and ai puts one of Roblox's own into the open place under
    the name and parent it is given."""
    found = ctx.rbx("as", "tree", "--limit", "3", timeout=60).get("results") or []
    ctx.expect(0 < len(found) <= 3 and all(row.get("id") and row.get("name") for row in found), f"as: {found}")
    ctx.open_studio()
    ctx.rbx("ai", "446111271", "--parent", "Workspace.Trees", "--name", "Found", "--wait-job", "60", timeout=180)
    ctx.expect(ctx.luau("return workspace.Trees.Found ~= nil") is True, "ai")


SCENARIOS = [
    Scenario("MCP-001", "tool answers a client", "small", tool_answers_a_client, needs_studio=False),
    Scenario("MCP-002", "batch goes on after a correction", "small", batch_goes_on_after_a_correction, needs_studio=False),
    Scenario("MCP-003", "tool registers itself", "small", tool_registers_itself, needs_studio=False),
    Scenario("MCP-004", "pictures in the answer", "small", pictures_in_the_answer),
    Scenario("TOOL-001", "kept checks", "small", kept_checks),
    Scenario("TOOL-002", "test in one call", "small", test_in_one_call),
    Scenario("TOOL-003", "edits go straight into Studio", "small", edits_go_straight_into_studio),
    Scenario("TOOL-004", "place is saved where it is", "small", place_is_saved_where_it_is),
    Scenario("TOOL-005", "frame rate mode", "small", frame_rate_mode),
    Scenario("TOOL-006", "plugins of Studio", "small", plugins_of_studio),
    Scenario("TOOL-007", "serve while it runs", "small", serve_while_it_runs),
    Scenario("TOOL-013", "turns in one Studio", "small", turns_in_one_studio),
    Scenario("TOOL-014", "kept checks stay true", "small", kept_checks_stay_true),
    Scenario("TOOL-015", "windows of Studio", "small", windows_of_studio),
    Scenario("TOOL-008", "store asset into the place", "small", store_asset_into_the_place),
]
