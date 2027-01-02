"""What goes with the start of a test and what is read from it: conditions, setup, fixtures, lag, input by touch,
mouse and gamepad, and where memory and traffic go (matrix/files.md, SESS rows)."""

from __future__ import annotations

import json
import shutil
import subprocess
import sys
import time

from areas.films import HELD_CAMERA, WALL, _middle
from areas.looks import _pixels, _red, _size
from run import HEADLESS, Context, Scenario, ScenarioSkip

PAD = (
    "local s = Instance.new('ScreenGui') s.Name = 'Pad' s.Parent = game.StarterGui "
    "local function button(name, x) local b = Instance.new('TextButton') b.Name = name b.Text = name b.Size = UDim2.fromOffset(120, 80) b.Position = UDim2.fromOffset(x, 200) b.Parent = s return b end "
    "button('One', 500) button('Two', 650) local k = button('Knob', 800) "
    "local c = Instance.new('LocalScript') c.Name = 'Count' c.Source = [[local U = game:GetService('UserInputService') local s = script.Parent "
    "for _, n in { 'One', 'Two' } do s[n].Activated:Connect(function() s:SetAttribute(n, (s:GetAttribute(n) or 0) + 1) end) end "
    "U.InputBegan:Connect(function(i) if i.KeyCode ~= Enum.KeyCode.Unknown then s:SetAttribute('Key', i.KeyCode.Name) end end) "
    "U.InputChanged:Connect(function(i) if i.KeyCode == Enum.KeyCode.Thumbstick1 and i.Position.Magnitude > 0.5 then s:SetAttribute('Stick', true) end end) "
    "local held U.InputEnded:Connect(function(i) if i.UserInputType == Enum.UserInputType.MouseButton1 then held = nil end end) "
    "s.Knob.InputBegan:Connect(function(i) if i.UserInputType == Enum.UserInputType.MouseButton1 then held = i.Position end end) "
    "U.InputChanged:Connect(function(i) if held and i.UserInputType == Enum.UserInputType.MouseMovement then s:SetAttribute('Dragged', math.round(i.Position.X - held.X)) end end)]] c.Parent = s return true"
)
SEEN = "return game.Players.LocalPlayer.PlayerGui.Pad:GetAttributes()"


def _stop(ctx: Context):
    ctx.rbx("play", "-x", ok=None, timeout=120)


def start_waits_and_answers(ctx: Context):
    """SESS-001: a start runs --setup, waits for --until, --client-until and --until-console in this order, answers
    both results and ends the session with --stop-after."""
    ctx.open_studio()
    done = ctx.rbx(
        "play", "-s", "--setup", "workspace:SetAttribute('Set', 5) task.delay(1, function() print('all is ready') end)",
        "--until", "workspace:GetAttribute('Set') == 5", "--client-until", "workspace:GetAttribute('Set') == 5", "--until-console", "all is ready",
        "--result", "return workspace:GetAttribute('Set') + 1", "--client-result", "return workspace:GetAttribute('Set') + 2", "--stop-after", timeout=300,
    )
    ctx.expect(done.get("result") == 6 and done.get("clientResult") == 7, f"both results: {str(done.json)[:800]}")
    ctx.expect(done.get("untilConsole") and done.get("stopped"), f"the console line and the end: {str(done.json)[:800]}")
    ctx.expect(ctx.rbx("status", ok=None, timeout=60).get("playState") != "playing", "the session is over")


def start_condition_is_remembered(ctx: Context):
    """SESS-002: --remember keeps a start's condition for every later start; --plain goes without it once."""
    ctx.open_studio()
    kept = ctx.root / "RENIUM" / "start.luau"
    slow = "task.delay(2, function() workspace:SetAttribute('Loaded', true) end)"
    loaded = "return workspace:GetAttribute('Loaded') == true"
    ctx.write("src/ServerScriptService/Main.server.luau", slow + "\n")
    ctx.rbx("ps", "--yes", timeout=120)
    try:
        ctx.rbx("play", "-s", "--until", "workspace:GetAttribute('Loaded')", "--remember", "--stop-after", timeout=300)
        ctx.expect("Loaded" in kept.read_text(encoding="utf-8"), "RENIUM/start.luau")
        later = ctx.rbx("play", "-s", "--result", loaded, "--stop-after", timeout=300)
        ctx.expect(later.get("result") is True, f"a later start waits: {str(later.json)[:600]}")
    finally:
        _stop(ctx)
        kept.unlink(missing_ok=True)


def fixture_around_a_session(ctx: Context):
    """SESS-003: a fixture's setup stays while the session runs, teardown and verify run at its end, and a verify
    that is not true fails."""
    ctx.open_studio()
    fixture = {"ready": "workspace ~= nil", "setup": "shared.Row = 3", "teardown": "shared.Row = nil workspace:SetAttribute('Torn', true)", "verify": "return shared.Row == nil"}
    ctx.write("shop.json", json.dumps(fixture))
    try:
        ctx.rbx("play", "-s", "--fixture", "shop.json", timeout=300)
        ctx.expect(ctx.rbx("l", "--server", "return shared.Row", timeout=60).get("results") == [3], "setup stays")
        ctx.rbx("play", "-x", "--fixture", "shop.json", timeout=120)
        ctx.write("bad.json", json.dumps(dict(fixture, verify="return shared.Row == 1")))
        bad = ctx.rbx("test", "--fixture", "bad.json", ok=None, timeout=300)
        ctx.expect(bad.code != 0 and "verify" in (bad.stdout + bad.stderr).lower(), f"a verify that fails: {bad.stdout[:500]} {bad.stderr[:300]}")
    finally:
        _stop(ctx)


def lag_of_a_whole_test(ctx: Context):
    """SESS-004: play -s --net gives the test's client that delay, and Studio's own values are back after it."""
    ctx.open_studio()
    before = ctx.rbx("net", "show", timeout=60).json
    ctx.rbx("play", "-s", "--net", "high", timeout=300)
    try:
        ctx.rbx("wait", "--server", "game.Players:GetPlayers()[1]:GetNetworkPing() > 0.15", "-t", "60", timeout=120)
    finally:
        _stop(ctx)
    after = ctx.rbx("net", "show", timeout=60).json
    ctx.expect(after == before, f"Studio's own values: {str(before)[:400]} -> {str(after)[:400]}")


def touch_drag_and_gamepad(ctx: Context):
    """SESS-005: two fingers press two buttons, the mouse drags a knob, and a gamepad's button and stick reach the
    game; --read and --sample tell what came of it."""
    ctx.open_studio()
    ctx.luau(PAD)
    ctx.rbx("play", "-s", "--device", "iPad 10th Generation", timeout=300)
    try:
        ctx.rbx("inp", "-p", "1", "touch", "1", "Pad.One", "touch", "2", "Pad.Two", "touch-up", "2", "touch-up", "1", timeout=60)
        seen = ctx.rbx("lc", SEEN, "1", timeout=60).get("results")[0]
        ctx.expect(seen.get("One") == 1 and seen.get("Two") == 1, f"two fingers: {seen}")
        ctx.rbx("dev", "set", "1280x720", timeout=60)
        ctx.rbx("inp", "-p", "1", "drag", "Pad.Knob", "960,240", timeout=60)
        seen = ctx.rbx("lc", SEEN, "1", timeout=60).get("results")[0]
        ctx.expect(60 <= (seen.get("Dragged") or 0) <= 140, f"the drag: {seen}")
        ctx.rbx("inp", "-p", "1", "key", "ButtonX", "stick", "L", "0,1", "wait", "300", "stick", "L", "0,0", timeout=60)
        seen = ctx.rbx("lc", SEEN, "1", timeout=60).get("results")[0]
        ctx.expect(seen.get("Stick") is True, f"the stick: {seen}")
        walked = ctx.rbx("inp", "-p", "1", "hold", "W", "800", "--sample", "root(me).AssemblyLinearVelocity.Magnitude", "--read", "Pad.One.Text", timeout=60)
        ctx.expect("One" in json.dumps(walked.get("read")) and walked.get("samples"), f"--read and --sample: {str(walked.json)[:800]}")
    finally:
        _stop(ctx)


def gamepad_of_a_forgotten_test(ctx: Context):
    """SESS-101: a gamepad that Studio still has from a test whose background process ended plays in the next test."""
    ctx.open_studio()
    ctx.luau(PAD)
    press = ("inp", "-p", "1", "key", "ButtonX")
    try:
        for after in ("the first test", "a test nobody remembers"):
            ctx.rbx("play", "-s", timeout=300)
            ctx.rbx(*press, timeout=90)
            seen = ctx.rbx("lc", SEEN, "1", timeout=60).get("results")[0]
            ctx.expect(seen.get("Key") == "ButtonX", f"{after}: {seen}")
            ctx.rbx("dm", "stop", ok=None, timeout=60)
            _stop(ctx)
    finally:
        _stop(ctx)


BUTTONS = (
    "local c = Instance.new('LocalScript') c.Name = 'Buttons' c.Source = [[local me = game.Players.LocalPlayer "
    "local function count(kind) return function(i) if i.UserInputType.Name:find('Gamepad') then "
    "local n = kind .. i.KeyCode.Name me:SetAttribute(n, (me:GetAttribute(n) or 0) + 1) end end end "
    "local U = game:GetService('UserInputService') U.InputBegan:Connect(count('Down')) U.InputEnded:Connect(count('Up'))]] "
    "c.Parent = game.StarterPlayer.StarterPlayerScripts return true"
)


def a_gamepad_holds_lets_go_and_comes_back(ctx: Context):
    """SESS-601: a gamepad's button stays down from one command to the next, beside keys and other controls, goes up
    when a list fails, is timed by --profile and is not down in the next Play, which has the gamepad again."""
    ctx.open_studio()
    ctx.luau(BUTTONS)
    inp = lambda *args, **how: ctx.rbx("inp", "-p", "1", *args, timeout=90, **how)
    counts = lambda: ctx.rbx("lc", "return game.Players.LocalPlayer:GetAttributes()", "1", timeout=60).get("results")[0] or {}
    ctx.rbx("play", "-s", timeout=300)
    try:
        held = inp("kd", "ButtonA")
        ctx.expect(held.get("inputMethod") == "gamepad" and held.get("heldGamepadButtons") == ["ButtonA"], f"a held button: {held.json}")
        ctx.expect(held.get("gamepadObserved") == {"ButtonA": True}, f"the game has it: {held.json}")
        more = inp("trigger", "R2", "0.7", "stick", "R", "0.5,0", "key", "E")
        ctx.expect(more.get("inputMethod") == "gamepad+virtual" and more.get("heldGamepadButtons") == ["ButtonA"], f"beside a key: {more.json}")
        ctx.expect(more.get("gamepadTriggers") == {"ButtonR2": 0.7} and more.get("gamepadSticks") == {"Thumbstick2": [0.5, 0]}, f"trigger and stick: {more.json}")
        seen = counts()
        ctx.expect(seen.get("DownButtonA") == 1 and "UpButtonA" not in seen, f"down all the time: {seen}")
        failed = inp("kd", "ButtonX", "click", "Shop.Missing", ok=False)
        ctx.expect_in("Action 2 of 2", failed.error, "which action failed")
        late = time.monotonic() + 10
        while not {"UpButtonA", "UpButtonX"} <= set(seen := counts()) and time.monotonic() < late:
            time.sleep(0.3)
        ctx.expect({"DownButtonX", "UpButtonA", "UpButtonX"} <= set(seen), f"all are up after a failure: {seen}")
        timed = inp("key", "ButtonB", "--profile", "0.5")
        ctx.expect(timed.get("profile") and counts().get("UpButtonB") == 1, f"--profile: {str(timed.json)[:800]}")
        inp("kd", "ButtonY")
        _stop(ctx)
        ctx.rbx("play", "-s", timeout=300)
        again = inp("key", "ButtonA")
        ctx.expect(again.get("inputMethod") == "gamepad" and not again.get("heldGamepadButtons"), f"in the next Play: {again.json}")
        seen = counts()
        ctx.expect(seen.get("DownButtonA") == 1 and "DownButtonY" not in seen, f"nothing is left of the last one: {seen}")
    finally:
        _stop(ctx)


def _titled(ctx: Context) -> str:
    """What only the window of this Studio has in its title, which names the file with its folders."""
    return f"{ctx.root.resolve().name}\\{ctx.place}"


def a_minimized_studio_is_seen_on_linux(ctx: Context):
    """SESS-602: on Linux a minimized Studio comes back behind the window somebody works in, without the focus, for a
    picture and for a film, and both show the game."""
    ctx.open_studio()
    if HEADLESS:
        return
    if sys.platform != "linux" or not shutil.which("xdotool"):
        raise ScenarioSkip("needs an X11 desktop with xdotool")
    x = lambda *args: subprocess.run(["xdotool", *args], stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30).stdout.split()
    work = subprocess.Popen([sys.executable, "-I", "-c", "import tkinter as t; w = t.Tk(className='ownwork'); w.geometry('400x220+40+40'); w.mainloop()"], stdin=subprocess.DEVNULL)
    studio = []
    try:
        own = x("search", "--sync", "--onlyvisible", "--class", "ownwork")[-1]
        x("windowactivate", "--sync", own)
        ctx.luau(WALL + HELD_CAMERA)
        title = _titled(ctx)
        studio = [window for window in x("search", "--name", "Roblox Studio") if title in " ".join(x("getwindowname", window))]
        ctx.expect(len(studio) == 1, f"the window of {title}: {studio}")
        picture, film = ctx.root / "minimized.png", ctx.root / "minimized.mp4"

        def sees(*command: str):
            x("windowminimize", "--sync", studio[0])
            ctx.expect(studio[0] not in x("search", "--onlyvisible", "--name", "Roblox Studio"), "it is minimized")
            told = ctx.rbx(*command, timeout=120)
            # Others may work on this desktop too, so another window may have it by now.
            ctx.expect(x("getactivewindow") != studio, f"{command[0]}: Studio {studio} leaves the focus to {own}")
            return told

        sees("sc", "--studio", "--crop", "0.45,0.45,0.1,0.1", "-o", str(picture))
        rows = _pixels(picture)
        pixel = rows[len(rows) // 2][len(rows[0]) // 2]
        ctx.expect(_red(pixel), f"the picture shows the wall: {pixel}")
        sees("rs", "--studio", "--max-seconds", "1", "-o", str(film))
        time.sleep(1.5)
        done = ctx.rbx("re", "--no-review", timeout=120)
        ctx.expect((done.get("frames") or 0) > 5 and not done.get("hidden"), f"the film: {str(done.json)[:800]}")
        pixel = _middle(ctx, film, "--at-ms", "500")
        ctx.expect(_red(pixel), f"the film shows the wall: {pixel}")
    finally:
        for window in studio:
            x("windowactivate", window)
        work.kill()
        work.wait(timeout=30)


def _sized(title: str, width: int, height: int):
    """Gives the window of the place `title` this size, without the focus."""
    if sys.platform == "win32":
        import ctypes
        from ctypes import wintypes

        user, found = ctypes.windll.user32, []
        user.SetWindowPos.argtypes = [wintypes.HWND, wintypes.HWND] + [ctypes.c_int] * 4 + [wintypes.UINT]

        @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
        def look(window, _):
            text = ctypes.create_unicode_buffer(300)
            user.GetWindowTextW(window, text, 300)
            if user.IsWindowVisible(window) and title in text.value and "Roblox Studio" in text.value:
                found.append(window)
            return True

        user.EnumWindows(look, 0)
        for window in found:
            user.ShowWindow(window, 4)
            user.SetWindowPos(window, None, 20, 20, width, height, 0x14)
        return len(found)
    x = lambda *args: subprocess.run(["xdotool", *args], stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30).stdout.split()
    found = [window for window in x("search", "--name", "Roblox Studio") if title in " ".join(x("getwindowname", window))]
    for window in found:
        x("windowsize", window, str(width), str(height))
    return len(found)


def a_film_goes_on_as_the_window_grows(ctx: Context):
    """SESS-603: a film of Studio goes on while its window becomes much larger than it was at the start, and shows the
    3D view before and after that at one size."""
    ctx.open_studio()
    if HEADLESS:
        return
    if sys.platform == "darwin" or sys.platform == "linux" and not shutil.which("xdotool"):
        raise ScenarioSkip("needs Windows, or an X11 desktop with xdotool")
    ctx.luau(WALL + HELD_CAMERA)
    title, film = _titled(ctx), ctx.root / "grows.mp4"
    ctx.expect(_sized(title, 1000, 700) == 1, f"one window of {title}")
    time.sleep(1)
    small = ctx.root / "small.png"
    ctx.rbx("sc", "--studio", "-o", str(small), timeout=60)
    ctx.rbx("rs", "--studio", "-o", str(film), "--max-seconds", "60", timeout=120)
    time.sleep(1.5)
    _sized(title, 1700, 1000)
    time.sleep(2)
    large = ctx.root / "large.png"
    ctx.rbx("sc", "--studio", "-o", str(large), timeout=60)
    (width, height), (wide, high) = _size(small), _size(large)
    ctx.expect(wide * high > 1.5 * width * height, f"the view grew: {width}x{height} to {wide}x{high}")
    ended = ctx.rbx("re", "--no-review", timeout=180)
    ctx.expect(ended.get("durationMs") > 3000 and ended.get("frames") > 60, f"it went on: {str(ended.json)[:800]}")
    for at in (300, ended.get("durationMs") - 300):
        pixel = _middle(ctx, film, "--at-ms", str(at))
        ctx.expect(_red(pixel), f"at {at} ms: {pixel}")


KIT = """<Item class="Model" referent="A"><Properties><string name="Name">Kit</string></Properties>
<Item class="Part" referent="B"><Properties><string name="Name">Lid</string><bool name="Anchored">true</bool></Properties></Item>
<Item class="PackageLink" referent="C"><Properties><string name="Name">PackageLink</string>
<Content name="PackageIdSerialize"><url>rbxassetid://999999999999999</url></Content><int64 name="VersionIdSerialize">1</int64></Properties></Item>
</Item>"""


def an_edit_inside_a_package(ctx: Context):
    """SESS-604: an edit inside a package of Roblox reaches Studio with its notice answered, and names the package as
    changed the first time; a push of another one too, and the package keeps its link."""
    ctx.close_studio()
    # Only a place file brings a package along: no command of Renium makes one.
    made, other = ctx.root / "kit.rbxlx", ctx.root / "imported"
    ctx.rbx("bep", "-o", str(made), timeout=120)
    text = made.read_text("utf-8")
    at = text.index("</Properties>", text.index('<Item class="ServerStorage"')) + len("</Properties>")
    made.write_text(text[:at] + KIT + text[at:], "utf-8")
    ctx.rbx("pi", str(made), "-r", str(other), timeout=120)
    (ctx.root / ctx.place).unlink()
    ctx.rbx("bep", "-o", str(ctx.root / ctx.place), cwd=other, timeout=120)
    ctx.open_studio()
    look = "local k = game.ServerStorage.Kit local l = k:FindFirstChildOfClass('PackageLink') return { k.Lid.Transparency, k.Lid.CanCollide, l ~= nil, l and l.PackageId }"
    ctx.expect(ctx.luau(look)[2], f"the package in Studio: {ctx.luau(look)}")
    ctx.rbx("pl", "-s", "ServerStorage", timeout=120)
    told = ctx.rbx("prop", "ServerStorage.Kit.Lid", "-n", "Transparency", "-j", "0.5", "--yes", timeout=120)
    ctx.expect(told.get("autoDesyncedPackages") == ["ServerStorage.Kit"], f"a direct edit: {told.json}")
    again = ctx.rbx("prop", "ServerStorage.Kit.Lid", "-n", "CanCollide", "-j", "false", "--yes", timeout=120)
    ctx.expect(not again.get("autoDesyncedPackages"), f"the next one: {again.json}")
    ctx.expect(ctx.luau(look)[:3] == [0.5, False, True], f"in Studio: {ctx.luau(look)}")


PLAYS_WITH = """local input = game:GetService("UserInputService")
local KINDS = { "Touch", "Keyboard", "Mouse", "Gamepad" }
shared.PlaysWith = {}
local function note()
	local has = {}
	for _, kind in KINDS do
		if input[kind .. "Enabled"] then
			table.insert(has, kind)
		end
	end
	shared.PlaysWith[input.PreferredInput.Name .. ": " .. table.concat(has, " ")] = true
end
note()
input:GetPropertyChangedSignal("PreferredInput"):Connect(note)
for _, kind in KINDS do
	input:GetPropertyChangedSignal(kind .. "Enabled"):Connect(note)
end
input.InputBegan:Connect(function(object)
	shared.Key = shared.Key or object.KeyCode == Enum.KeyCode.E
end)
"""


def a_device_has_only_its_own_input(ctx: Context):
    """SESS-008: from its first line on a game sees touch alone on a phone and a tablet and a gamepad alone on a
    console, also after a key, which arrives; a picture has the whole screen; the answer names the selection and
    the virtual cursor."""
    ctx.open_studio()
    ctx.write("src/ReplicatedFirst/PlaysWith.client.luau", PLAYS_WITH)
    ctx.rbx("ps", "--yes", timeout=120)
    devices = {"iPhone 16 Pro": "Touch: Touch", "iPad 10th Generation": "Touch: Touch", "Xbox One": "Gamepad: Gamepad"}
    try:
        for device, expected in devices.items():
            ctx.rbx("play", "-r", "-p", "1", "--device", device, timeout=300)
            ctx.rbx("inp", "-p", "1", "wait", "4000", "key", "E", timeout=60)
            seen = ctx.rbx("lc", "return { shared.Key, shared.PlaysWith }", "1", timeout=60).get("results")[0]
            ctx.expect(seen == [True, {expected: True}], f"{device}: {seen}")
            picture = ctx.rbx("sc", "-p", "1", timeout=60)
            ctx.expect(picture.get("clickAs"), f"the whole screen of {device}: {picture.json}")
        told = ctx.rbx("inp", "-p", "1", "key", "DPadDown", timeout=60).get("changed")
        ctx.expect("virtual cursor off" in json.dumps(told), f"selection and cursor: {told}")
    finally:
        _stop(ctx)


def where_memory_and_traffic_go(ctx: Context):
    """SESS-006: perf scene, assets and network answer for a play client, and network names a remote that fires."""
    ctx.open_studio()
    ctx.rbx("play", "-s", "--setup", "local r = Instance.new('RemoteEvent') r.Name = 'Tick' r.Parent = game.ReplicatedStorage task.spawn(function() while true do r:FireAllClients(string.rep('x', 100)) task.wait() end end)", timeout=300)
    try:
        for what in ("scene", "assets"):
            ctx.expect(ctx.rbx("perf", what, "-p", "1", timeout=120).json, f"perf {what}")
        traffic = ctx.rbx("perf", "network", "-p", "1", "--seconds", "3", timeout=120)
        ctx.expect("Tick" in json.dumps(traffic.json), f"the remote: {str(traffic.json)[:800]}")
    finally:
        _stop(ctx)


def queries_of_the_guide(ctx: Context):
    """SESS-007: the query language: classes, values, parts of values, attributes, parents, or and not; --where
    below a path; --count-by."""
    ctx.rbx("ba", "--batch", "-", stdin=json.dumps([
        {"op": "add", "parent": "Workspace", "name": "Slab", "class": "Part", "props": {"Size": [60, 1, 4], "Transparency": 0.5}, "attrs": {"Owner": "Ada"}, "tags": ["Lava"]},
        {"op": "add", "parent": "Workspace", "name": "Post", "class": "Part", "props": {"Size": [1, 60, 1]}},
    ]), timeout=60)

    def names(*query: str) -> set:
        return {row["n"] for row in ctx.rbx("f", *query, "--all", timeout=60).json}

    cases = {
        ("Workspace", "is:Part Size.X>50"): {"Slab"},
        ("Workspace", "is:Part Size.Y>50"): {"Post"},
        ("Workspace", "is:Part (Size.X>50 or Size.Y>50)"): {"Slab", "Post"},
        ("Workspace", "is:Part Size.X>50 Transparency=0.5"): {"Slab"},
        ("Workspace", "@Owner"): {"Slab"},
        ("Workspace", "tag:Lava"): {"Slab"},
        ("Workspace", "Value=hello"): {"Sign"},
        ("Workspace", "Parent.Name=Props is:StringValue"): {"Sign"},
    }
    for query, expected in cases.items():
        ctx.expect(names(*query) == expected, f"f {' '.join(query)}: {names(*query)}, not {expected}")
    counted = ctx.rbx("f", "Workspace", "is:Part", "--count-by", "Transparency", timeout=60)
    ctx.expect(counted.json == {".5": 1, "0": 3}, f"--count-by: {counted.json}")


SCENARIOS = [
    Scenario("SESS-001", "start waits and answers", "small", start_waits_and_answers),
    Scenario("SESS-002", "start condition is remembered", "small", start_condition_is_remembered),
    Scenario("SESS-003", "fixture around a session", "small", fixture_around_a_session),
    Scenario("SESS-004", "lag of a whole test", "small", lag_of_a_whole_test, exclusive=True),
    Scenario("SESS-005", "touch, drag and gamepad", "small", touch_drag_and_gamepad, exclusive=True),
    Scenario("SESS-101", "gamepad of a forgotten test", "small", gamepad_of_a_forgotten_test, exclusive=True),
    Scenario("SESS-601", "a gamepad holds, lets go and comes back", "small", a_gamepad_holds_lets_go_and_comes_back),
    Scenario("SESS-602", "a minimized Studio on Linux is seen", "small", a_minimized_studio_is_seen_on_linux, platforms=("posix",), exclusive=True),
    Scenario("SESS-603", "a film as Studio's window grows", "small", a_film_goes_on_as_the_window_grows, exclusive=True),
    Scenario("SESS-604", "an edit inside a package of Roblox", "small", an_edit_inside_a_package),
    Scenario("SESS-006", "where memory and traffic go", "small", where_memory_and_traffic_go),
    Scenario("SESS-007", "queries of the guide", "small", queries_of_the_guide, needs_studio=False),
    Scenario("SESS-008", "a device has only its own input", "small", a_device_has_only_its_own_input, exclusive=True),
]
