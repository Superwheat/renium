"""Studio without a window, and what ends at a bad moment: a process of a test, an opening, a place that is closed or
saved while its game runs (matrix/files.md, SESS-009 and on)."""

from __future__ import annotations

import concurrent.futures
import http.server
import json
import os
import re
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path

from areas.lifecycle import _env, _spawn
from areas.looks import _size
from areas.play import _own_test_windows, _poll, _stop
from areas.playtest import _requests, _server
from run import HEADLESS, LOCAL, RBX, Context, Scenario, ScenarioSkip, terminate_pids


def _runs(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


def _windowless(ctx: Context) -> int:
    """Opens the place without a window and answers with the process of its engine."""
    if not HEADLESS:
        raise ScenarioSkip("this Studio has a window")
    ctx.open_studio()
    return ctx.rbx("status", timeout=60).pointer("/clients/0/pid")


def a_place_without_a_window(ctx: Context):
    """SESS-009: a place without a window opens once, keeps no history to undo, and is never held back or heard."""
    pid = _windowless(ctx)
    again = ctx.rbx("so", ctx.place, timeout=120)
    ctx.expect(again.get("alreadyOpen") is True and again.get("pid") == pid, f"a second so: {again.json}")
    kept = ctx.luau("local history = game:GetService('ChangeHistoryService') history:SetWaypoint('a') local part = Instance.new('Part', workspace) part.Name = 'Kept' history:SetWaypoint('b') pcall(history.Undo, history) task.wait(0.2) local there = workspace:FindFirstChild('Kept') ~= nil part:Destroy() return there")
    ctx.expect(kept is True, "an undo takes nothing back")
    for command, said in ((("fps",), "full rate"), (("audio",), "never heard")):
        told = ctx.rbx(*command, ok=None, timeout=60)
        ctx.expect(said in json.dumps(told.json) + told.error, f"{command}: {str(told.json)[:600]} {told.error[:300]}")


def an_engine_that_ends(ctx: Context):
    """SESS-010: when the engine of a place without a window is ended from outside, the next command opens the place
    again, answers, and says that it ended and what became of its changes; a command that runs in a test meanwhile
    says so at once, and changes a few seconds old are kept."""
    pid = _windowless(ctx)
    ctx.luau("local part = Instance.new('Part') part.Name = 'NotSaved' part.Parent = workspace return true")
    terminate_pids([pid])
    after = ctx.rbx("l", "--edit", "return workspace:FindFirstChild('NotSaved') == nil", timeout=120)
    lost = after.get("results") == [True]
    ctx.expect((lost or "came back" in after.stderr) and "has ended" in after.stderr and "changes" in after.stderr, f"after the end of the engine: {after.json} {after.stderr[:800]}")
    ctx.luau("workspace:SetAttribute('Kept', 1) return true")
    time.sleep(8)
    ctx.rbx("play", "-s", timeout=300)
    pid = ctx.rbx("status", timeout=60).pointer("/clients/0/pid")
    with concurrent.futures.ThreadPoolExecutor() as pool:
        running = pool.submit(ctx.rbx, "l", "--server", "task.wait(40) return 1", ok=False, timeout=90)
        time.sleep(2)
        terminate_pids([pid])
        ended = time.monotonic()
        told = running.result().error
    took = time.monotonic() - ended
    ctx.expect(took < 15 and re.search("ended|closed or crashed", told), f"the command that ran, {took:.1f} s later: {told[:600]}")
    after = ctx.rbx("l", "--edit", "return workspace:GetAttribute('Kept')", timeout=120)
    # Where this variable names a folder for its settings, Rodium finds no copy of them, except on a Mac.
    if sys.platform == "darwin" or not os.environ.get("RENIUM_ISOLATE_DIR"):
        ctx.expect(after.get("results") == [1], f"changes a few seconds old: {after.json} {after.stderr[:800]}")


def a_place_nobody_uses(ctx: Context):
    """SESS-012: a place without a window that nobody uses for a while closes, and comes back with its unsaved changes
    when it is opened again, and one stays open under a long run, a detached one and Live Sync. The program is
    asked for 20 seconds instead of 30 minutes, and for 100 under Live Sync, which asks Studio twice a minute."""
    pid = _windowless(ctx)
    ctx.rbx("sx", "--terminate", timeout=90)
    program = ctx.rbx("cfg", "get", "studioHeadlessProgram", timeout=60).json
    quick = ctx.root / "quick-headless"
    seconds = ctx.root / "idle-seconds"
    seconds.write_text("20", encoding="utf-8")
    quick.write_text(f'#!/bin/bash\nfor word; do [ "$last" != --idle ] || word=$(cat "{seconds}"); words+=("$word"); last=$word; done\nexec "{program}" "${{words[@]}}"\n', encoding="utf-8")
    quick.chmod(0o755)
    ctx.rbx("cfg", "set", "studioHeadlessProgram", str(quick), timeout=60)
    try:
        opened = ctx.rbx("so", ctx.place, "--headless", timeout=200)
        pid = opened.get("pid")
        ctx.luau("local part = Instance.new('Part') part.Name = 'NotSaved' part.Parent = workspace return true")
        deadline = time.monotonic() + 90
        while time.monotonic() < deadline and _runs(pid):
            time.sleep(1)
        ctx.expect(not _runs(pid), "a place that nobody uses closes")
        back = ctx.rbx("so", ctx.place, "--headless", timeout=200)
        ctx.expect("came back" in json.dumps(back.json) + back.stderr, f"what so says of them: {back.json} {back.stderr[:600]}")
        ctx.expect(ctx.luau("return workspace:FindFirstChild('NotSaved') ~= nil") is True, "the unsaved change is there")
        pid = back.get("pid")
        ctx.rbx("play", "-s", timeout=300)
        with concurrent.futures.ThreadPoolExecutor() as pool:
            waiting = pool.submit(ctx.rbx, "l", "--server", "task.wait(2900)", "-t", "3000", ok=None, timeout=120)
            time.sleep(30)
            ctx.expect(_runs(pid), "a long run keeps its place open")
            _stop(ctx)
            waiting.result()
        ctx.rbx("play", "-s", timeout=300)
        ctx.rbx("l", "--server", "--detach", "soak", "task.wait(3000)", "--lifetime", "3000", timeout=60)
        time.sleep(30)
        ctx.expect(_runs(pid), "a detached run keeps its place open")
        ctx.rbx("sx", "--terminate", timeout=90)
        seconds.write_text("100", encoding="utf-8")
        pid = ctx.rbx("so", ctx.place, "--headless", timeout=200).get("pid")
        ctx.rbx("lon", "--wait", "60", timeout=120)
        time.sleep(115)
        ctx.expect(_runs(pid), "Live Sync keeps its place open")
    finally:
        ctx.rbx("cfg", "set", "studioHeadlessProgram", program, timeout=60)
        ctx.rbx("sx", "--terminate", ok=None, timeout=90)
        ctx.reopen_studio()


def ten_players_without_a_window(ctx: Context):
    """SESS-011: a test without windows takes more players than one with them, each on a client of its own, and all of
    them end with it."""
    _windowless(ctx)
    try:
        begun = ctx.rbx("play", "-s", "-p", "10", "--result", "#game.Players:GetPlayers()", timeout=600)
        ctx.expect(begun.get("result") == 10, f"ten players: {str(begun.json)[:900]}")
        names = {ctx.rbx("lc", "return game.Players.LocalPlayer.Name", str(player), timeout=60).get("results")[0] for player in (1, 5, 10)}
        ctx.expect(names == {"Player1", "Player5", "Player10"}, f"each on its own client: {names}")
    finally:
        _stop(ctx)
    ctx.expect(len(ctx.rbx("cs", timeout=60).get("clients")) == 1, "only Edit is left")


def a_process_of_a_test_that_ends(ctx: Context):
    """SESS-013: when a player or the server of a test is ended from outside, play -x still ends the rest, the daemon's
    log names that process and none that play -x ended, and the place has its changes and the next test."""
    ctx.open_studio()
    log = LOCAL / "logs" / "daemon.log"
    begun = log.stat().st_size
    ctx.rbx("l", "--edit", "local part = Instance.new('Part') part.Name = 'Kept' part.Parent = workspace return true", timeout=60)

    def told(pids: list) -> list:
        text = log.read_bytes()[begun:].decode("utf-8", "replace")
        return [pid for pid in pids if f"Studio {pid} ended, not by Renium" in text]

    try:
        for role in ("play-client", "play-server"):
            ctx.rbx("play", "-s", "-p", "2", timeout=300)
            test = _own_test_windows(ctx, ctx.rbx("cs", timeout=60))
            pids = [window["pid"] for window in test]
            ended = next(window["pid"] for window in test if window["role"] == role)
            terminate_pids([ended])
            if role == "play-client":
                ctx.expect(_server(ctx, "return 1").get("results") == [1], "the server goes on")
            stopped = ctx.rbx("play", "-x", timeout=120)
            ctx.expect(stopped.seconds < 30, f"play -x after the end of the {role}: {stopped.seconds:.0f} s")
            ctx.expect(_poll(ctx, lambda: ended in told(pids)), f"the log of {role} {ended} among {pids}: {told(pids)}")
            time.sleep(4)
            # Players whose server is gone end by themselves.
            ctx.expect(role == "play-server" or told(pids) == [ended], f"nobody else is told: {told(pids)}")
            ctx.expect(not _own_test_windows(ctx, ctx.rbx("cs", timeout=60)), "nothing of the test is left")
        again = ctx.rbx("play", "-s", "--result", "#game.Players:GetPlayers()", "--stop-after", timeout=300)
        ctx.expect(again.get("result") == 1, f"the next test: {str(again.json)[:600]}")
        ctx.expect(ctx.rbx("l", "--edit", "return workspace:FindFirstChild('Kept') ~= nil", timeout=60).get("results") == [True], "Edit has its changes")
    finally:
        _stop(ctx)
        ctx.rbx("l", "--edit", "local part = workspace:FindFirstChild('Kept') if part then part:Destroy() end return true", ok=None, timeout=60)


class _Ear(http.server.BaseHTTPRequestHandler):
    heard: list = []

    def do_GET(self):
        self.heard.append(self.path)
        self.send_response(200)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def log_message(self, *_):
        pass


def closed_while_its_game_saves(ctx: Context):
    """SESS-014: sx --terminate during a test without a window gives the game its time in BindToClose, and a game that
    stands still does not hold the closing up."""
    _windowless(ctx)
    _Ear.heard.clear()
    ear = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _Ear)
    threading.Thread(target=ear.serve_forever, daemon=True).start()
    try:
        asks = f"game:GetService('HttpService'):GetAsync('http://localhost:{ear.server_port}/' .. workspace:GetAttribute('Kind') .. step)"
        ctx.write("src/ServerScriptService/Closes.server.luau", f"game:BindToClose(function()\n\tfor step = 1, 6 do\n\t\ttask.wait(0.3)\n\t\t{asks}\n\tend\nend)\n")
        for kind, start in (("solo", ()), ("two", ("-p", "2")), ("run", ("--mode", "run"))):
            ctx.rbx("ps", "--yes", timeout=120)
            _requests(ctx, "true")
            ctx.rbx("play", "-s", *start, "--setup", f"workspace:SetAttribute('Kind', '{kind}')", timeout=300)
            _server(ctx, f"local step = 0 {asks}")
            ctx.rbx("sx", "--terminate", timeout=90)
            ctx.studio_open = False
            steps = [path for path in _Ear.heard if kind in path]
            ctx.expect(steps == [f"/{kind}{step}" for step in range(7)], f"what the game did while its place closed ({kind}): {steps}")
            ctx.open_studio()
        ctx.rbx("play", "-s", "--setup", "task.delay(2, function() while true do end end)", timeout=300)
        time.sleep(3)
        closed = ctx.rbx("sx", "--terminate", timeout=90)
        ctx.studio_open = False
        ctx.expect(closed.get("closed") is True and closed.seconds < 45, f"a game that stands still: {closed.seconds:.0f} s {closed.json}")
    finally:
        ear.shutdown()
        if not ctx.studio_open:
            ctx.open_studio()


def a_level_only_for_a_moment(ctx: Context):
    """SESS-015: the graphics level of one picture, one film, one test or a simulated phone is gone after it, and
    Studio's own stays."""
    ctx.open_studio()

    def level(*player: str) -> int:
        return ctx.rbx("gfx", *player, timeout=60).pointer("/settings/play")

    def stays(wanted: int, when: str, *player: str):
        seen = [level(*player)]
        time.sleep(2)
        seen.append(level(*player))
        ctx.expect(seen == [wanted, wanted], f"{when}: {seen}, not {wanted}")

    one = ("-p", "1")
    try:
        ctx.rbx("gfx", "set", "--play", "9", timeout=60)
        stays(9, "set in Edit")
        ctx.rbx("play", "-s", timeout=300)
        stays(9, "in the test", *one)
        ctx.rbx("sc", *one, "--level", "8", "level.png", timeout=120)
        stays(9, "after a picture at 8", *one)
        ctx.rbx("rs", *one, "--level", "5", timeout=120)
        time.sleep(1)
        during = level(*one)
        ctx.rbx("re", timeout=120)
        ctx.expect(during == 5, f"during the film at 5: {during}")
        stays(9, "after a film at 5", *one)
        ctx.rbx("rs", *one, "--level", "4", "--max-seconds", "1", timeout=120)
        ctx.expect(_poll(ctx, lambda: level(*one) == 9, 15), "9 after a film at 4 that ended by itself")
        ctx.rbx("re", timeout=120)
        ctx.rbx("gfx", "4", *one, timeout=60)
        stays(4, "set for the test", *one)
        ctx.rbx("play", "-x", timeout=120)
        stays(9, "after the test")
        ctx.rbx("dev", "set", "iPhone 14", timeout=60)
        ctx.rbx("dev", "off", timeout=60)
        stays(9, "after a phone")
    finally:
        _stop(ctx)
        ctx.rbx("dev", "off", ok=None, timeout=60)
        ctx.rbx("gfx", "restore", ok=None, timeout=60)


def saved_while_a_test_runs(ctx: Context):
    """SESS-016: save during each kind of test writes the changes of Edit and nothing of the test, which goes on."""
    ctx.open_studio()
    names = []
    try:
        for start in ((), ("-p", "1", "--mode", "play"), ("--mode", "run")):
            ctx.rbx("play", "-s", *start, timeout=300)
            _server(ctx, "local folder = Instance.new('Folder') folder.Name = 'OfTheTest' folder.Parent = workspace return true")
            for _ in range(2):
                names.append(f"Mid{len(names)}")
                ctx.rbx("l", "--edit", f"local folder = Instance.new('Folder') folder.Name = '{names[-1]}' folder.Parent = workspace return true", timeout=60)
                ctx.expect(ctx.rbx("save", timeout=120).get("persistence") == "saved", f"save during play -s {start}")
            ctx.expect(_server(ctx, "return workspace:FindFirstChild('OfTheTest') ~= nil").get("results") == [True], f"the test goes on: {start}")
            _stop(ctx)
        ctx.expect(ctx.rbx("status", timeout=60).get("persistence") == "saved", "and counts as saved afterwards")
        for name in (*names, "OfTheTest"):
            found = len(json.loads(ctx.rbx("q", ctx.place, "-n", name, timeout=60).stdout).get("matches") or [])
            ctx.expect(found == (name != "OfTheTest"), f"{name} in the saved file: {found}")
    finally:
        _stop(ctx)


def a_place_another_daemon_has(ctx: Context):
    """SESS-017: a second background process that is asked for an open place without a window names the one that has it,
    which goes on answering; once that one has stopped, the other opens the place."""
    _windowless(ctx)
    first = ctx.rbx("dm", "status", timeout=60).get("name")
    other = f"other-{os.getpid()}"
    try:
        asked = ctx.rbx("--daemon", other, "so", ctx.place, "--headless", ok=False, timeout=120)
        ctx.expect(first and first in asked.error, f"whose place it is ({first}): {asked.error[:600]}")
        ctx.expect(ctx.rbx("l", "--edit", "return 1", timeout=60).get("results") == [1], "the first one goes on")
        ctx.expect(ctx.rbx("--daemon", first, "l", "--edit", "return 2", timeout=60).get("results") == [2], "and answers by its name")
        ctx.rbx("sx", "--terminate", timeout=90)
        ctx.studio_open = False
        ctx.rbx("--daemon", other, "so", ctx.place, "--headless", timeout=200)
        ctx.expect(ctx.rbx("--daemon", other, "l", "--edit", "return 3", timeout=60).get("results") == [3], "the other one opens it")
    finally:
        ctx.rbx("--daemon", other, "sx", "--terminate", ok=None, timeout=90)
        ctx.rbx("dm", "stop", other, ok=None, timeout=60)
        if not ctx.studio_open:
            ctx.open_studio()


def an_opening_cut_short(ctx: Context):
    """SESS-018: when the command that opens a place without a window is ended on its way, the next command has the
    place soon, in one Studio."""
    _windowless(ctx)
    try:
        for index, after in enumerate((0.2, 0.4, 0.6, 0.9, 1.3)):
            ctx.rbx("sx", "--terminate", timeout=90)
            ctx.studio_open = False
            process = _spawn(ctx, ["so", ctx.place, "--headless"], ctx.root / f"cut-{index}.txt")
            time.sleep(after)
            process.kill()
            process.wait(timeout=30)
            following = ctx.rbx("l", "--edit", "return 1", timeout=90) if index % 2 else ctx.rbx("so", ctx.place, "--headless", timeout=90)
            ctx.studio_open = True
            ctx.expect(following.seconds < 30, f"ended after {after} s, the next command took {following.seconds:.0f} s")
            ctx.guard_binding()
            ctx.expect(len(ctx.rbx("cs", timeout=60).get("clients")) == 1, "one Studio has it")
    finally:
        if not ctx.studio_open:
            ctx.open_studio()


TRAILS = """local parts = {}
for index = 1, 40 do
	local part, one, other, trail = Instance.new("Part"), Instance.new("Attachment"), Instance.new("Attachment"), Instance.new("Trail")
	part.Anchored, part.CanCollide, part.Size = true, false, Vector3.one
	one.Position, other.Position = Vector3.yAxis, -Vector3.yAxis
	trail.Attachment0, trail.Attachment1, trail.Lifetime = one, other, 0.01 + index % 10 * 0.01
	one.Parent, other.Parent, trail.Parent = part, part, part
	part.Parent = workspace
	parts[index] = part
end
game:GetService("RunService").Heartbeat:Connect(function()
	local turn = os.clock() * 6
	for index, part in parts do
		part.Position = Vector3.new(math.cos(turn + index) * 15, 6 + index % 7, math.sin(turn + index) * 15)
	end
end)
"""


def a_game_of_short_trails_filmed(ctx: Context):
    """SESS-019: a game that draws many trails of a few hundredths of a second is filmed while it runs, twice, and the
    test lives on."""
    ctx.open_studio()
    ctx.write("src/ServerScriptService/Trails.server.luau", TRAILS)
    ctx.rbx("ps", "--yes", timeout=120)
    try:
        for _ in range(2):
            ctx.rbx("play", "-s", timeout=300)
            ctx.rbx("rs", "-p", "1", timeout=120)
            time.sleep(6)
            film = ctx.rbx("re", timeout=120)
            ctx.expect(Path(film.get("path")).stat().st_size > 10_000 and film.get("frames") > 30, f"the film: {str(film.json)[:600]}")
            ctx.expect(_server(ctx, "return #workspace:GetChildren() > 40").get("results") == [True], "the test lives on")
            _stop(ctx)
    finally:
        _stop(ctx)


BOX = """local gui = Instance.new("ScreenGui")
gui.Name, gui.IgnoreGuiInset, gui.ResetOnSpawn = "AtOnce", true, false
local box = Instance.new("TextBox")
box.Name, box.AnchorPoint, box.Position, box.Size = "Word", Vector2.new(0.5, 0.5), UDim2.fromScale(0.5, 0.3), UDim2.fromOffset(320, 50)
box.Text, box.ClearTextOnFocus, box.Parent = "", false, gui
local button = Instance.new("TextButton")
button.Name, button.AnchorPoint, button.Position, button.Size = "Go", Vector2.one, UDim2.fromScale(1, 1), UDim2.fromOffset(90, 40)
button.Text, button.Parent = "0", gui
local script = Instance.new("LocalScript")
script.Source = "local button = script.Parent button.Activated:Connect(function() button.Text += 1 end)"
script.Parent = button
gui.Parent = game.StarterGui
return true
"""


def input_right_as_a_test_starts(ctx: Context):
    """SESS-020: a click into a box, text and a click in the last corner arrive in the first moment of each test; a
    picture has the size of the view, or the one that is asked for."""
    ctx.open_studio()
    ctx.rbx("l", "--edit", BOX, timeout=60)
    seen = "local gui = game.Players.LocalPlayer.PlayerGui.AtOnce return gui.Word.Text .. '|' .. gui.Go.Text"
    try:
        for index in range(3):
            ctx.rbx("play", "-s", timeout=300)
            ctx.rbx("inp", "-p", "1", "click", "AtOnce.Word", "text", f"first{index}", "key", "Return", "click", "AtOnce.Go", timeout=60)
            ctx.expect(ctx.rbx("lc", seen, "1", timeout=60).get("results") == [f"first{index}|1"], f"test {index}: text and a click at once")
            ctx.rbx("inp", "-p", "1", "click", "AtOnce.Go", timeout=60)
            ctx.expect(ctx.rbx("lc", seen, "1", timeout=60).get("results") == [f"first{index}|2"], f"test {index}: a second click")
            if index == 0 and HEADLESS:
                view = ctx.rbx("lc", "local size = workspace.CurrentCamera.ViewportSize return size.X, size.Y", "1", timeout=60).get("results")
                for name, asked, size in (("view", (), view), ("asked", ("--size", "1280x720"), [1280, 720])):
                    ctx.rbx("sc", "-p", "1", *asked, f"{name}.png", timeout=120)
                    ctx.expect(list(_size(ctx.root / f"{name}.png")) == size, f"the picture's size ({name}), not {size}")
            _stop(ctx)
    finally:
        _stop(ctx)
        ctx.rbx("l", "--edit", "game.StarterGui.AtOnce:Destroy() return true", ok=None, timeout=60)


def an_engine_that_ends_under_live_sync(ctx: Context):
    """SESS-021: when the engine of a place ends while Live Sync is on, or in the middle of a push, the next command
    opens it again and the files' changes of that time are in Studio."""
    _windowless(ctx)
    file = "src/ServerScriptService/Live.server.luau"
    ctx.write(file, "-- one\n")
    ctx.rbx("ps", "--yes", timeout=120)
    ctx.rbx("lon", "--wait", "60", timeout=120)
    source = "return game.ServerScriptService.Live.Source"
    try:
        terminate_pids([ctx.rbx("status", timeout=60).pointer("/clients/0/pid")])
        ctx.write(file, "-- two\n")
        ctx.rbx("l", "--edit", "return 1", timeout=120)
        ctx.rbx("lst", "--wait", "60", timeout=120)
        ctx.expect(_poll(ctx, lambda: ctx.rbx("l", "--edit", source, ok=None, timeout=60).get("results") == ["-- two\n"], 40), "what was written while Studio was gone")
        ctx.rbx("lof", timeout=60)
        many = ctx.root / "src/ServerStorage/Many"
        many.mkdir(parents=True)
        for index in range(1500):
            (many / f"M{index}.luau").write_text(f"return {index}\n", encoding="utf-8")
        pid = ctx.rbx("status", timeout=60).pointer("/clients/0/pid")
        push = _spawn(ctx, ["ps", "--yes"], ctx.root / "push.txt")
        time.sleep(1)
        terminate_pids([pid])
        push.wait(timeout=180)
        ctx.rbx("ps", "--yes", timeout=300)
        ctx.expect(ctx.rbx("l", "--edit", "return #game.ServerStorage.Many:GetChildren()", timeout=120).get("results") == [1500], "the second push has all of it")
    finally:
        ctx.rbx("lof", ok=None, timeout=60)


def a_chat_that_ends(ctx: Context):
    """SESS-022: Studio and the background process stay when the chat that started them ends with everything it
    started."""
    _windowless(ctx)
    ctx.rbx("sx", "--terminate", timeout=90)
    ctx.studio_open = False
    ctx.rbx("dm", "stop", timeout=60)
    told = ctx.root / "chat.txt"
    with told.open("w") as out:
        chat = subprocess.Popen(["bash", "-c", '"$@"; echo "ended with $?"; sleep 600', "chat", RBX, "so", ctx.place, "--headless"], cwd=ctx.root, env=_env(ctx), stdin=subprocess.DEVNULL, stdout=out, stderr=out, start_new_session=True)
    try:
        ctx.expect(_poll(ctx, lambda: "ended with 0" in told.read_text(), 200), f"the chat opens it: {told.read_text()[:600]}")
        ctx.studio_open = True
        pid = ctx.rbx("status", timeout=60).pointer("/clients/0/pid")
    finally:
        os.killpg(chat.pid, signal.SIGKILL)
        chat.wait(timeout=30)
    time.sleep(3)
    ctx.expect(ctx.rbx("l", "--edit", "return 1", timeout=60).get("results") == [1], "it answers after the chat")
    ctx.expect(ctx.rbx("status", timeout=60).pointer("/clients/0/pid") == pid, "the same Studio")


SCENARIOS = [
    Scenario("SESS-009", "a place without a window", "small", a_place_without_a_window),
    Scenario("SESS-010", "an engine that ends", "small", an_engine_that_ends),
    Scenario("SESS-011", "ten players without a window", "small", ten_players_without_a_window, exclusive=True),
    Scenario("SESS-012", "a place nobody uses", "small", a_place_nobody_uses, platforms=("posix",), exclusive=True),
    Scenario("SESS-013", "a process of a test that ends", "small", a_process_of_a_test_that_ends),
    Scenario("SESS-014", "closed while its game saves", "small", closed_while_its_game_saves),
    Scenario("SESS-015", "a level only for a moment", "small", a_level_only_for_a_moment, exclusive=True),
    Scenario("SESS-016", "saved while a test runs", "small", saved_while_a_test_runs),
    Scenario("SESS-017", "a place another daemon has", "small", a_place_another_daemon_has),
    Scenario("SESS-018", "an opening cut short", "small", an_opening_cut_short),
    Scenario("SESS-019", "a game of short trails filmed", "small", a_game_of_short_trails_filmed),
    Scenario("SESS-020", "input right as a test starts", "small", input_right_as_a_test_starts, exclusive=True),
    Scenario("SESS-021", "an engine that ends under Live Sync", "small", an_engine_that_ends_under_live_sync),
    Scenario("SESS-022", "a chat that ends", "small", a_chat_that_ends, platforms=("posix",)),
]
