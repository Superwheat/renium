"""Measurements that name the cause: what an event costs after it began, which lamps draw their shadows again,
what one script takes in every second, and what a measurement leaves behind (matrix/play.md, MEAS rows)."""

from __future__ import annotations

import os
import re
import subprocess
import time

from run import HEADLESS, RBX, Context, Scenario

from areas.looks import _played, _stop
from areas.play import _only_scratch_studio, _poll

# Work of a script under a name, in a function of its own, while an attribute says so.
WORK = (
    "local function petsStep() local t = os.clock() while os.clock() - t < 0.012 do end end "
    "while true do task.wait() if workspace:GetAttribute('Busy') then debug.profilebegin('reniumWork') petsStep() debug.profileend() end end"
)


def _client(ctx: Context, code: str):
    return ctx.rbx("lc", code, "1", timeout=60).get("results")[0]


def _busy(ctx: Context):
    _client(ctx, "workspace:SetAttribute('Busy', true) return true")
    ctx.rbx("lc", "--detach", "work", WORK, "1", timeout=60)


def one_scope_over_time(ctx: Context):
    """MEAS-101: analyze finds a label in several recordings with a line for each, in every second and in one
    frame; a list of names may be thousands of characters long; means explains a name of the engine; compare
    takes recordings in turns; a second stop says that it read the same recording."""
    _played(ctx)
    try:
        _busy(ctx)
        files = []
        for number, busy in enumerate(("true", "false", "true", "false")):
            _client(ctx, f"workspace:SetAttribute('Busy', {busy}) return true")
            files.append(str(ctx.root / f"{number}.gprx"))
            ctx.rbx("perf", "-p", "1", "--seconds", "2", "--out", files[-1], timeout=120)
        lines = ctx.rbx("perf", "analyze", files[0], files[1], "--scope", "reniumWork", timeout=120)
        ctx.expect("0.gprx" in str(lines.json) and "1.gprx" in str(lines.json), f"a line for each: {str(lines.json)[:900]}")
        names = "|".join(["reniumWork"] + [f"NoSuchName{number}" for number in range(200)])
        ctx.expect(len(names) > 2500, "a long list")
        found = ctx.rbx("perf", "analyze", files[0], "--scope", names, timeout=60).get("scopes") or [{}]
        ctx.expect(11 < (found[0].get("ms") or 0) < 16, f"12 ms in every frame: {str(found)[:600]}")
        function = ctx.rbx("perf", "analyze", files[0], "--scope", "petsStep", timeout=60)
        ctx.expect("petsStep" in str(function.get("scopes") or function.get("functions")), f"a function of a script: {str(function.json)[:900]}")
        seconds = ctx.rbx("perf", "analyze", files[0], "--scope", "reniumWork", "--each", "second", timeout=60).get("each") or []
        ctx.expect(1 <= len(seconds) <= 4 and "reniumWork" in str(seconds[0]), f"--each second: {str(seconds)[:600]}")
        worst = ctx.rbx("perf", "analyze", files[0], "--worst", "scripts", "--top", "1", timeout=60)
        ctx.expect("reniumWork" in str(worst.get("worst")), f"--worst scripts: {str(worst.json)[:900]}")
        frame = ctx.rbx("perf", "analyze", files[0], "--frame", str(found[0]["worstFrame"]), timeout=60)
        ctx.expect("reniumWork" in str(frame.json), f"--frame: {str(frame.json)[:900]}")
        compared = ctx.rbx("perf", "compare", *files, timeout=120)
        ctx.expect(compared.get("turns") == 2 and -15 < compared.pointer("/cpuMs/difference") < -10, f"compare A B A B, 12 ms less in B: {str(compared.json)[:1100]}")
        once = ctx.rbx("perf", "compare", *files[:2], timeout=120)
        ctx.expect("A B A B" in str(once.json), f"one of each proves nothing: {str(once.json)[:900]}")
        means = str(ctx.rbx("perf", "means", "updatePerform", timeout=60).get("means"))
        ctx.expect("updatePerform" in means and len(means) > 60, f"means: {means}")
        started = ctx.rbx("perf", "start", "-p", "1", "--seconds", "1", timeout=60)
        time.sleep(2)
        first = ctx.rbx("perf", "stop", "-p", "1", timeout=60)
        twice = ctx.rbx("perf", "stop", "-p", "1", ok=False, timeout=60)
        ctx.expect("no recording has started since" in twice.stdout + twice.stderr, f"a stop without a start: {twice.stdout} {twice.stderr}")
        again = ctx.rbx("perf", "stop", "-p", "1", "--capture", str(started.get("captureId")), timeout=60)
        ctx.expect(first.get("frames") and again.get("frames") == first.get("frames"), f"read again by its name: {str(again.json)[:400]}")
    finally:
        _stop(ctx)


def cost_after_an_event(ctx: Context):
    """MEAS-102: perf --since --every runs something again and again and shows in which half second after it the
    frames were long."""
    _played(ctx)
    try:
        event = "task.spawn(function() task.wait(0.55) local t = os.clock() while os.clock() - t < 0.35 do local f = os.clock() while os.clock() - f < 0.03 do end task.wait() end end)"
        told = ctx.rbx("perf", "-p", "1", "--seconds", "9", "--since", event, "--every", "3", "--top", "5", timeout=120)
        steps = told.pointer("/since/steps") or []
        work = {name: float(cpu) for name, cpu in re.findall(r"'([^':]+): \d+ frames[^']*?CPU ([\d.]+)", str(steps))}
        ctx.expect(len(work) == 6 and work["0.5 to 1 s"] > 15 + max(work[name] for name in work if name != "0.5 to 1 s"), f"long from 0.55 to 0.9 s: {work} {steps}")
        ctx.expect(told.pointer("/since/events") == 3, f"every 3 s in 9: {told.get('since')}")
        ctx.expect("sinceEvent" in str(told.get("slowestFrames")), f"when after the event: {str(told.get('slowestFrames'))[:900]}")
    finally:
        _stop(ctx)


def lamps_drawn_again(ctx: Context):
    """MEAS-103: perf changing --since tells for each half second which things make which lamps draw their shadows
    again and in what order to stop them; a lamp that reaches nothing that moves is not named."""
    _played(ctx)
    try:
        ctx.rbx("l", "--server", (
            "local function part(name, size, at) local p = Instance.new('Part') p.Name = name p.Anchored = true p.Size = size p.Position = at p.Parent = workspace return p end "
            "part('Hall', Vector3.new(60, 1, 60), Vector3.new(1000, 20, 0)) part('Fan', Vector3.new(4, 1, 1), Vector3.new(1000, 26, 0)) part('Crate', Vector3.new(4, 4, 4), Vector3.new(1010, 23, 5)) "
            "for name, at in { NearLamp = Vector3.new(1005, 32, 0), FarLamp = Vector3.new(1000, 32, -70) } do local l = Instance.new('PointLight') l.Name = name l.Shadows = true l.Range = 30 l.Brightness = 3 l.Parent = part(name .. 'Post', Vector3.new(1, 1, 1), at) end "
            "task.wait(0.2) game.Players:GetPlayers()[1].Character:PivotTo(CFrame.new(1000, 24, 20)) return true"
        ), timeout=60)
        time.sleep(2)
        event = "task.spawn(function() local t = os.clock() while os.clock() - t < 6 do workspace.Fan.CFrame *= CFrame.Angles(0, 0.2, 0) task.wait() end end)"
        told = ctx.rbx("perf", "changing", "-p", "1", "--since", event, "--seconds", "4", ok=None, timeout=180)
        ctx.expect("Fan" in str(told.json), f"what moves: {told.error[:300]} {str(told.json)[:1500]}")
        ctx.expect(re.search("6 of (6|12) sides of lamps drawn again: Workspace.Fan 6", str(told.get("steps"))), f"all sides of the near lamp: {told.get('steps')}")
        ctx.expect("FarLamp" not in str(told.json) and "Crate" not in str(told.json), f"what has no part in it: {str(told.json)[:1500]}")
    finally:
        _stop(ctx)


def measured_at_a_size(ctx: Context):
    """MEAS-104: perf --size measures at the size of a player's screen and gives the view its own size back, also
    when the command is cut off; the next perf records though the last one was."""
    _played(ctx)
    try:
        size = "local s = workspace.CurrentCamera.ViewportSize return { s.X, s.Y }"
        before = _client(ctx, size)
        told = ctx.rbx("perf", "-p", "1", "--seconds", "2", "--size", "1440p", timeout=120)
        ctx.expect("2560x1440" in str(told.get("viewport")), f"--size 1440p: {told.get('viewport')}")
        ctx.expect(_client(ctx, size) == before, f"the size before {before}, after {_client(ctx, size)}")
        env = dict(os.environ, RENIUM_PLACE=str(ctx.root / ctx.place))
        cut = subprocess.Popen([RBX, "perf", "-p", "1", "--seconds", "60"], cwd=ctx.root, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        time.sleep(4)
        cut.kill()
        cut.wait(timeout=30)
        time.sleep(1)
        next_one = ctx.rbx("perf", "-p", "1", "--seconds", "2", timeout=120)
        ctx.expect((next_one.get("frames") or 0) > 10, f"after one that was cut off: {str(next_one.json)[:600]}")
    finally:
        _stop(ctx)


def a_slow_player_and_errors(ctx: Context):
    """MEAS-105: perf says that a player was slowed by pf, and lists the errors of the game; pf off and the
    measurement after it is as before."""
    ctx.open_studio()
    ctx.luau("local s = Instance.new('LocalScript') s.Name = 'Round' s.Source = [[error('the round has no map')]] s.Parent = game.StarterPlayer.StarterPlayerScripts return true")
    _played(ctx, "-p", "1", "--mode", "play")
    try:
        ctx.rbx("lc", "--detach", "sums", "while true do task.wait() local x = 1 for i = 1, 400000 do x = math.sin(x) end end", "1", timeout=60)
        plain = ctx.rbx("perf", "-p", "1", "--seconds", "2", timeout=120)
        ctx.rbx("pf", "use", "4x", "-p", "1", timeout=60)
        slowed = ctx.rbx("perf", "-p", "1", "--seconds", "3", timeout=120)
        ctx.expect("works 4 times slower" in str(slowed.json) and "times slower" not in str(plain.json), f"marked as slowed: {str(slowed.json)[:1100]}")
        ctx.expect("the round has no map" in str(slowed.get("errors")), f"the game's errors: {slowed.get('errors')}")
        times = [found.pointer("/splitMs/scripts") or 0 for found in (plain, slowed)]
        ctx.expect(2 * times[0] < times[1] < 7 * times[0], f"the same work at a quarter of the speed: {times}")
        ctx.rbx("pf", "off", "-p", "1", timeout=60)
        ctx.expect(ctx.rbx("pf", "show", "-p", "1", timeout=60).get("timesSlower") == 1, "pf off")
    finally:
        ctx.rbx("pf", "off", "-p", "1", ok=None, timeout=60)
        _stop(ctx)


def what_a_join_waits_for(ctx: Context):
    """MEAS-106: play -s --join tells what a joining player waited for, by phase and script."""
    ctx.open_studio()
    ctx.luau("local s = Instance.new('LocalScript') s.Name = 'SlowStart' s.Source = [[local t = os.clock() while os.clock() - t < 0.5 do end]] s.Parent = game.ReplicatedFirst return true")
    try:
        joined = ctx.rbx("play", "-s", "--join", timeout=300)
        told = joined.get("join") or {}
        ctx.expect(all("SlowStart" in str(told.get(part)) for part in ("scripts", "frozen")) and "ready" in str(told.get("phases")), f"--join: {told}")
    finally:
        _stop(ctx)


def choices_of_a_measurement(ctx: Context):
    """MEAS-107: --budget, --step and --top say what is counted and how finely, analyze picks threads and counters,
    stop takes the capture by its name, and changing and assets answer without an event."""
    _played(ctx)
    try:
        _busy(ctx)
        began = ctx.rbx("perf", "start", "-p", "1", "--seconds", "2", timeout=60)
        time.sleep(3)
        tight = ctx.rbx("perf", "stop", "-p", "1", "--capture", str(began.get("captureId")), "--budget", "8", timeout=60)
        ctx.expect("than 8 ms" in str(tight.get("overBudget")) and float(str(tight.get("overBudget")).split("%")[0]) > 90, f"12 ms of work against 8: {tight.get('overBudget')}")
        kept = str(tight.get("capture"))
        main, workers = (str(ctx.rbx("perf", "analyze", kept, "--thread", name, timeout=60).get("scopes")) for name in ("main", "workers"))
        ctx.expect("main" in main and "main" not in workers and "workers" in workers, f"--thread: {main[:500]} {workers[:500]}")
        counters = str(ctx.rbx("perf", "analyze", kept, "--counter", "memory", timeout=60).json).lower()
        ctx.expect("memory" in counters and "network" not in counters, f"--counter: {counters[:900]}")
        fine = ctx.rbx("perf", "-p", "1", "--seconds", "4", "--since", "workspace:SetAttribute('Fine', 1)", "--step", "0.25", "--top", "3", timeout=120)
        ctx.expect("0.25 to 0.5 s" in str(fine.get("since")), f"--step: {fine.get('since')}")
        two = ctx.rbx("perf", "scene", "-p", "1", "--seconds", "4", "--top", "1", timeout=120)
        ctx.expect(len(two.pointer("/drawing/models") or []) <= 2, f"--top 1: {str(two.json)[:900]}")
    finally:
        _stop(ctx)


def level_of_a_player_with_its_own_process(ctx: Context):
    """MEAS-108: a level given to a player with a process of its own stays with it while Edit is asked and given
    another, and ends with the test; perf says of an ordinary Play alone that its FPS are lower than a player's."""
    ctx.open_studio()
    if not HEADLESS:
        ctx.rbx("gfx", "auto", timeout=60)
    _played(ctx, "-p", "1", "--mode", "play")
    level = lambda *player: ctx.rbx("gfx", *player, timeout=60).pointer("/settings/play")
    try:
        before = level()
        ctx.rbx("gfx", "set", "--play", "21", "-p", "1", timeout=60)
        ctx.rbx("l", "--server", (
            "for x = 1, 8 do local p = Instance.new('Part') p.Anchored = true p.Size = Vector3.new(2, 4, 2) p.Position = Vector3.new(x * 6 - 27, 2, -20) p.Parent = workspace "
            "local l = Instance.new('PointLight') l.Shadows = true l.Range = 20 l.Parent = p end "
            "local fan = workspace.Part:Clone() fan.Name = 'Fan' fan.Position = Vector3.new(0, 8, -18) fan.Parent = workspace return true"
        ), timeout=60)
        _client(ctx, "local c = workspace.CurrentCamera c.CameraType = Enum.CameraType.Scriptable c.CFrame = CFrame.lookAt(Vector3.new(0, 20, 20), Vector3.new(0, 0, -20)) return true")
        ctx.rbx("lc", "--detach", "spin", "while true do task.wait() workspace.Fan.CFrame *= CFrame.Angles(0, 0.1, 0) end", "1", timeout=60)
        shadows = lambda: _client(ctx, "task.wait(1) local most = 0 for _ = 1, 30 do task.wait() most = math.max(most, game:GetService('Stats').ShadowsDrawcallCount) end return most")
        drawn = shadows() > 0
        ctx.expect(drawn or HEADLESS, "lamps draw shadows at level 21")
        ctx.rbx("gfx", "set", "--play", "3", "-p", "1", timeout=60)
        for asked in (("play",), ("gfx",), ("gfx", "set", "--play", "15")):
            ctx.rbx(*asked, timeout=60)
            ctx.expect((level("-p", "1"), shadows()) == (3, 0), f"level 3 and no shadows after rbx {' '.join(asked)}: {level('-p', '1')}, {shadows()}")
        ctx.expect("process of its own" in str(ctx.rbx("gfx", "set", "--play", "15", timeout=60).get("note")), "whose level that is")
        own = ctx.rbx("perf", "-p", "1", "--seconds", "1", timeout=120)
        ctx.expect(own.get("ordinaryPlay") is None, f"no note for a player of its own: {own.get('ordinaryPlay')}")
        _stop(ctx)
        time.sleep(3)
        if HEADLESS and before == 0 and level() != 0:
            # Without a window nothing makes a level automatic that Studio has saved.
            ctx.expect("which Studio saved during a test" in str(ctx.rbx("status", timeout=60).json), "status tells of the level that Studio saved")
            ctx.expect_in("without a window", str(ctx.rbx("gfx", "restore", timeout=60).get("note")), "what gfx restore can't put back")
        else:
            ctx.expect(level() == before, f"the level from before the test, {before}: {level()}")
        _played(ctx)
        shared = ctx.rbx("perf", "-p", "1", "--seconds", "1", timeout=120)
        ctx.expect("more FPS than these" in str(shared.get("ordinaryPlay")), f"the note of an ordinary Play: {str(shared.json)[:600]}")
    finally:
        _stop(ctx)
        ctx.rbx("gfx", "restore", ok=None, timeout=60)


def no_more_frames_than_asked(ctx: Context):
    """MEAS-109: rbx fps 30 -p 1 draws 30 frames a second for that player alone, the server keeps its rate, and it
    ends with the test or with default. A number above its own rate does not make it faster."""
    _played(ctx, "-p", "1", "--mode", "play")
    beats = "local n, began = 0, os.clock() local c = game:GetService('RunService').Heartbeat:Connect(function() n += 1 end) task.wait(3) c:Disconnect() return n / (os.clock() - began)"
    try:
        if HEADLESS:
            ctx.expect_in("without a window", ctx.rbx("fps", "30", "-p", "1", ok=False, timeout=60).error, "a Studio that draws for nobody")
            return
        ctx.rbx("fps", "30", "-p", "1", timeout=60)
        ctx.expect(28 < _client(ctx, beats) < 31, f"30 frames a second: {_client(ctx, beats)}")
        server = ctx.rbx("l", "--server", beats, timeout=60).get("results")[0]
        ctx.expect(server > 45, f"the server: {server}")
        _stop(ctx)
        _played(ctx)
        ctx.rbx("fps", "30", "-p", "1", timeout=60)
        ctx.expect(28 < _client(ctx, beats) < 31, f"in an ordinary Play: {_client(ctx, beats)}")
        ctx.rbx("fps", "default", "-p", "1", timeout=60)
        own = _client(ctx, beats)
        ctx.rbx("fps", "500", "-p", "1", timeout=60)
        above = _client(ctx, beats)
        ctx.expect(own > 45 and abs(above - own) < 0.1 * own, f"let go, then held above that: {own}, {above}")
        ctx.rbx("fps", "30", "-p", "1", timeout=60)
        _stop(ctx)
        time.sleep(3)
        ctx.expect(ctx.rbx("fps", timeout=60).get("mode") != "cap", "after the test")
    finally:
        _stop(ctx)


def slow_from_the_join_on(ctx: Context):
    """MEAS-110: play -s --pf 6x has the player slow from the first line of its first script, play -r again, and
    also one that joins later; --net slow goes with it."""
    ctx.open_studio()
    ctx.luau("local s = Instance.new('LocalScript') s.Name = 'First' s.Source = [[local least, x = math.huge, 1 for _ = 1, 5 do local t = os.clock() for i = 1, 1000000 do x = math.sin(x) end least = math.min(least, os.clock() - t) end game.Players.LocalPlayer:SetAttribute('First', least)]] s.Parent = game.ReplicatedFirst return true")
    first = lambda player="1": ctx.rbx("lc", "local p = game.Players.LocalPlayer while not p:GetAttribute('First') do task.wait() end return p:GetAttribute('First')", player, timeout=120).get("results")[0]
    try:
        ctx.rbx("play", "-s", timeout=300)
        fast = first()
        _stop(ctx)
        begun = ctx.rbx("play", "-s", "--pf", "6x", timeout=300)
        ctx.expect(begun.get("slower") == 6 and "6 times slower" in str(begun.get("network")), f"what it says: {begun.json}")
        slow = [first()]
        ctx.rbx("play", "--add-players", "1", timeout=300)
        slow.append(first("2"))
        ctx.rbx("play", "-r", timeout=300)
        slow.append(first())
        # The server works at full speed; a busy computer may have slowed the one look at the first player.
        sums = "local least, x = math.huge, 1 for _ = 1, 20 do local t = os.clock() for i = 1, 1000000 do x = math.sin(x) end least = math.min(least, os.clock() - t) task.wait() end return least"
        fast = min(fast, ctx.rbx("l", "--server", sums, timeout=120).get("results")[0])
        ctx.expect(min(slow) > 2 * fast, f"the first work of each join against {fast}: {slow}")
        both = ctx.rbx("play", "-r", "--net", "slow", "--pf", "4x", timeout=300)
        ctx.expect("slow, 4 times slower" in str(both.get("network")), f"a slow line too: {both.json}")
    finally:
        _stop(ctx)


def variants_over_an_event(ctx: Context):
    """MEAS-111: perf --since with two variants runs the event with each in turns, finds the one that costs more,
    and says of two that are the same that no difference is shown."""
    _played(ctx)
    event = "task.spawn(function() local t = os.clock() while os.clock() - t < 1 do local f = os.clock() while os.clock() - f < _G.cost / 1000 do end task.wait() end end)"
    compare = lambda a, b: ctx.rbx("perf", "-p", "1", "--seconds", "6", "--every", "1", "--since", event, "--a", f"_G.cost = {a}", "--b", f"_G.cost = {b}", timeout=300)
    # What the event itself took more with B. Drawing can take less meanwhile and hide a part of it in cpuMs.
    event_ms = lambda told: sum(float(line.split(" ")[0]) for line in told.get("changed") or [] if "Script/delayedThreads" in line)
    # Without a graphics card there is no verdict, only the numbers.
    says = lambda told, words: re.search(f"{words}|has no graphics card", str(told.get("answer"))) is not None
    try:
        other = compare(1, 40)
        ctx.expect(event_ms(other) > 30 and says(other, "instead of"), f"39 ms more with B: {str(other.json)[:1200]}")
        same = compare(3, 3)
        # Where the display sets the rate, there is no word on the frame rate. Now and then three turns agree by chance
        # on a difference that is none, then on a small one.
        none = says(same, "no difference (shown|that can be measured)") or abs(same.pointer("/cpuMs/difference")) < 3
        ctx.expect(abs(event_ms(same)) < 3 and none, f"the same twice: {str(same.json)[:1200]}")
    finally:
        _stop(ctx)


def every_studio_unlocked(ctx: Context):
    """MEAS-112: fps unlock --global reaches the Studio that is open and one that opens later, also once the daemon
    started anew, until default --global takes it back; a number holds one window alone."""
    ctx.open_studio()
    ctx.expect_in("holds one window", ctx.rbx("fps", "30", "--global", ok=False, timeout=60).error, "a number for every Studio")
    if HEADLESS:
        return
    _only_scratch_studio(ctx)
    found = ctx.rbx("fps", "status", "--global", timeout=60).get("mode")

    def own(*asked):
        told = ctx.rbx("fps", *(asked or ("status",)), "--global", timeout=60)
        pid = ctx.rbx("cs", timeout=60).pointer("/clients/0/pid")
        return next((one for one in told.get("processes") or [] if one.get("pid") == pid), {})

    try:
        first = own("unlock")
        ctx.expect(first.get("unlocked") and first.get("mode") == "unlock", f"the Studio that is open: {first}")
        ctx.expect(ctx.rbx("fps", timeout=60).get("unlocked") is True, "fps of this window alone")
        ctx.close_studio()
        ctx.reopen_studio()
        unlocked = lambda: _poll(ctx, lambda: (lambda one: one if one.get("unlocked") else None)(own()), 20, 1)
        later = unlocked()
        ctx.expect(later and later["pid"] != first["pid"], f"the one that opened later: {later or own()}, before {first}")
        ctx.rbx("dm", "stop", ok=None, timeout=60)
        ctx.expect((unlocked() or {}).get("pid") == later["pid"], f"with a new daemon: {own()}")
        back = own("default")
        ctx.expect(not back.get("unlocked") and ctx.rbx("fps", timeout=60).get("mode") == "default", f"fps default --global: {back}")
    finally:
        ctx.rbx("fps", found if found in ("unlock", "default") else "default", "--global", ok=None, timeout=60)


SCENARIOS = [
    Scenario("MEAS-101", "one scope over time", "small", one_scope_over_time),
    Scenario("MEAS-102", "cost after an event", "small", cost_after_an_event),
    Scenario("MEAS-103", "lamps drawn again", "small", lamps_drawn_again),
    Scenario("MEAS-104", "measured at a size", "small", measured_at_a_size),
    Scenario("MEAS-105", "a slow player and errors", "small", a_slow_player_and_errors, exclusive=True),
    Scenario("MEAS-106", "what a join waits for", "small", what_a_join_waits_for),
    Scenario("MEAS-107", "choices of a measurement", "small", choices_of_a_measurement),
    Scenario("MEAS-108", "level of a player with its own process", "small", level_of_a_player_with_its_own_process, exclusive=True),
    Scenario("MEAS-109", "no more frames than asked", "small", no_more_frames_than_asked, exclusive=True),
    Scenario("MEAS-110", "slow from the join on", "small", slow_from_the_join_on, exclusive=True),
    Scenario("MEAS-111", "variants over an event", "small", variants_over_an_event),
    Scenario("MEAS-112", "every Studio unlocked", "small", every_studio_unlocked, platforms=("nt",), exclusive=True),
]
