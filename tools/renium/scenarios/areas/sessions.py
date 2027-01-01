"""What goes with the start of a test and what is read from it: conditions, setup, fixtures, lag, input by touch,
mouse and gamepad, and where memory and traffic go (matrix/files.md, SESS rows)."""

from __future__ import annotations

import json

from run import HEADLESS, Context, Scenario, ScenarioSkip, terminate_pids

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
        ctx.rbx("dev", "off", timeout=60)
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


def _windowless(ctx: Context) -> int:
    """Opens the place without a window and answers with the process of its engine."""
    if not HEADLESS:
        raise ScenarioSkip("this Studio has a window")
    ctx.open_studio()
    return ctx.rbx("status", timeout=60).pointer("/clients/0/pid")


def a_place_without_a_window(ctx: Context):
    """SESS-009: a place without a window opens once, keeps no history to undo, is never held back or heard, and a
    command for Studio's own window says that there is none."""
    pid = _windowless(ctx)
    again = ctx.rbx("so", ctx.place, timeout=120)
    ctx.expect(again.get("alreadyOpen") is True and again.get("pid") == pid, f"a second so: {again.json}")
    kept = ctx.luau("local history = game:GetService('ChangeHistoryService') history:SetWaypoint('a') local part = Instance.new('Part', workspace) part.Name = 'Kept' history:SetWaypoint('b') pcall(history.Undo, history) task.wait(0.2) local there = workspace:FindFirstChild('Kept') ~= nil part:Destroy() return there")
    ctx.expect(kept is True, "an undo takes nothing back")
    for command, said in ((("sp", "File"), "window"), (("fps",), "full rate"), (("audio",), "never heard")):
        told = ctx.rbx(*command, ok=None, timeout=60)
        ctx.expect(said in json.dumps(told.json) + told.error, f"{command}: {str(told.json)[:600]} {told.error[:300]}")


def changes_come_back_without_a_window(ctx: Context):
    """SESS-010: when the engine of a place without a window is ended from outside, the next command names the way on,
    and the place opens again with the changes that were not saved."""
    pid = _windowless(ctx)
    ctx.luau("local part = Instance.new('Part') part.Name = 'NotSaved' part.Anchored = true part.Parent = workspace return true")
    ctx.rbx("wait", "70s", timeout=120)
    terminate_pids([pid])
    gone = ctx.rbx("l", "--edit", "return 1", ok=False, timeout=60)
    ctx.expect("rbx ro" in gone.error, f"after the end of the engine: {gone.error[:600]}")
    opened = ctx.reopen_studio()
    ctx.log.append(json.dumps(opened.json)[:1500] + opened.stderr[:800])
    ctx.expect(ctx.luau("return workspace:FindFirstChild('NotSaved') ~= nil") is True, f"what was not saved: {str(opened.json)[:900]} {opened.stderr[:600]}")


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


SCENARIOS = [
    Scenario("SESS-001", "start waits and answers", "small", start_waits_and_answers),
    Scenario("SESS-002", "start condition is remembered", "small", start_condition_is_remembered),
    Scenario("SESS-003", "fixture around a session", "small", fixture_around_a_session),
    Scenario("SESS-004", "lag of a whole test", "small", lag_of_a_whole_test, exclusive=True),
    Scenario("SESS-005", "touch, drag and gamepad", "small", touch_drag_and_gamepad, exclusive=True),
    Scenario("SESS-006", "where memory and traffic go", "small", where_memory_and_traffic_go),
    Scenario("SESS-007", "queries of the guide", "small", queries_of_the_guide, needs_studio=False),
    Scenario("SESS-008", "a device has only its own input", "small", a_device_has_only_its_own_input, exclusive=True),
    Scenario("SESS-009", "a place without a window", "small", a_place_without_a_window),
    Scenario("SESS-010", "changes come back without a window", "small", changes_come_back_without_a_window),
    Scenario("SESS-011", "ten players without a window", "small", ten_players_without_a_window, exclusive=True),
]
