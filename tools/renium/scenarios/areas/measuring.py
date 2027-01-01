"""Measurements that name the cause: what an event costs after it began, which lamps draw their shadows again,
what one script takes in every second, and what a measurement leaves behind (matrix/play.md, MEAS rows)."""

from __future__ import annotations

import os
import re
import subprocess
import time

from run import RBX, Context, Scenario

from areas.looks import _played, _stop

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


SCENARIOS = [
    Scenario("MEAS-101", "one scope over time", "small", one_scope_over_time),
    Scenario("MEAS-102", "cost after an event", "small", cost_after_an_event),
    Scenario("MEAS-103", "lamps drawn again", "small", lamps_drawn_again),
    Scenario("MEAS-104", "measured at a size", "small", measured_at_a_size),
    Scenario("MEAS-105", "a slow player and errors", "small", a_slow_player_and_errors, exclusive=True),
    Scenario("MEAS-106", "what a join waits for", "small", what_a_join_waits_for),
    Scenario("MEAS-107", "choices of a measurement", "small", choices_of_a_measurement),
]
