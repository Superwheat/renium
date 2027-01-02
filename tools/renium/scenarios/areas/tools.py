"""The command line with a running Studio: what a test keeps, and what a command says when its Studio goes."""

from __future__ import annotations

import json
import os
import subprocess
import time
from pathlib import Path

from areas.lifecycle import _adapter, _env, _run
from run import RBX, Context, Scenario, ScenarioSkip

NO_WINDOW = 0x08000000 if os.name == "nt" else 0
# A release 99.0.0 of every component for every system, signed with a key that signs nothing else.
RELEASE_KEY = "6kpsY+KcUgq+9VB7Ey7F+ZVHdq6+vnuSQh7qaRRG0iw="
RELEASE_SIGNATURE = "xvgRrGoH1fpxUkIWbkBXibwc3rxJsA5xjbSpgWgeq4z5t30k2yZDcZjjs3x/HuFYrBOB29VpEWCm6Vnc9r50CA=="


def a_test_goes_on_as_its_setup_began_it(ctx: Context):
    """TOOL-101: a loop and a connection of --setup run until the test ends, `rbx go` walks with a character that has
    just spawned, and a path to a button may leave out the frames between."""
    ctx.open_studio()
    ctx.luau(
        "local shop, window, buy = Instance.new('ScreenGui'), Instance.new('Frame'), Instance.new('TextButton') "
        "shop.Name = 'Shop' window.Name = 'Window' window.Size, window.Position = UDim2.fromScale(0.5, 0.5), UDim2.fromScale(0.5, 0.5) buy.Name = 'Buy' buy.Size = UDim2.fromScale(1, 1) "
        "buy.Parent = window window.Parent = shop shop.Parent = game.StarterGui"
    )
    setup = """
        task.spawn(function() while true do shared.Turns = (shared.Turns or 0) + 1 task.wait(0.05) end end)
        game:GetService("RunService").Heartbeat:Connect(function() shared.Beats = (shared.Beats or 0) + 1 end)"""
    try:
        ctx.rbx("play", "-s", "--setup", setup, timeout=300)
        ctx.rbx("go", "Props.Crate[1]", timeout=120)
        ctx.rbx("inp", "click", "Shop.Buy", timeout=60)
        turns, beats = ctx.rbx("l", "--server", "local a, b = shared.Turns, shared.Beats task.wait(1) return shared.Turns - a, shared.Beats - b", timeout=60)["results"]
        ctx.expect(turns >= 3 and beats >= 5, f"within a second the loop ran {turns} times, the connection {beats}")
    finally:
        ctx.rbx("play", "-x", ok=None, timeout=120)


def a_command_whose_studio_ends_says_so(ctx: Context):
    """TOOL-102: a command that is under way when its Studio ends answers within seconds and names what helps."""
    ctx.open_studio()
    command = [RBX, "l", "--edit", "task.wait(100)", "-t", "110"]
    under_way = subprocess.Popen(command, cwd=ctx.root, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, creationflags=NO_WINDOW)
    try:
        time.sleep(2)
        ctx.rbx("sx", "--terminate", timeout=90)
        closed = time.monotonic()
        told, _ = under_way.communicate(timeout=60)
        waited = time.monotonic() - closed
    finally:
        under_way.kill()
    ctx.expect(waited < 10, f"it answered {waited:.0f} s after Studio had ended")
    ctx.expect(under_way.returncode != 0 and "rbx ro" in told, f"what it says: {told[:600]}")


def a_turn_in_a_studio_of_its_own(ctx: Context):
    """TOOL-104: turn --copy --own opens a Studio for the copy, and what it does there is not in the project's."""
    ctx.open_studio()
    env = dict(os.environ)
    env.pop("RENIUM_PLACE", None)
    command = [RBX, "turn", "lamps", "5", "light them", "--copy", "--own", "--", RBX, "l", "--edit", "workspace:SetAttribute('Lit', true) return 'in the copy'"]
    try:
        ran = subprocess.run(command, cwd=ctx.root, env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=400, creationflags=NO_WINDOW)
        ctx.expect(ran.returncode == 0 and "in the copy" in ran.stdout, f"turn --copy --own: {ran.stdout[-800:]}{ran.stderr[-800:]}")
        ctx.expect(ctx.luau("return workspace:GetAttribute('Lit') == nil") is True, "the Studio of the project is as it was")
    finally:
        ctx.rbx("turn", "lamps", "-x", ok=None, timeout=120)


def checks_and_watchers_go_as_told(ctx: Context):
    """TOOL-103: ck --strict finds what may be nil, --all also what the last commit had, and watchers look as often
    as --interval-ms says."""
    script = "src/ServerScriptService/Nil.server.luau"
    ctx.write(script, 'print(workspace:FindFirstChild("Gone").Name)\n')
    ctx.rbx("ck", "--types", script, timeout=180)
    strict = ctx.rbx("ck", "--strict", "--all", script, ok=None, timeout=180)
    ctx.expect_in("could be nil", json.dumps(strict.json), "ck --strict")
    ctx.write(script, "wait(2)\n")
    ctx.rbx("se", script, "--modernize", "--no-push", timeout=180)
    ctx.expect("task.wait(2)" in ctx.read(script), f"se --modernize: {ctx.read(script)}")
    for command, output, change in (
        (["sm", "--watch", "--interval-ms", "100", "--output", "map.json"], "map.json", "src/ServerScriptService/New.server.luau"),
        (["ad", "watch", "--interval-ms", "100"], "src/ReplicatedStorage/Config.luau", "data/config.json"),
    ):
        if command[0] == "ad":
            _adapter(ctx)
            ctx.rbx("ad", "build", timeout=60)
        watcher = subprocess.Popen([RBX, *command], cwd=ctx.root, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, creationflags=NO_WINDOW)
        try:
            time.sleep(2)
            ctx.write(change, '{"k":77}\n' if command[0] == "ad" else "print(77)\n")
            wanted = "77" if command[0] == "ad" else "New"
            deadline = time.monotonic() + 3
            while not ((ctx.root / output).is_file() and wanted in ctx.read(output)):
                ctx.expect(time.monotonic() < deadline, f"{command} did not see {change}")
                time.sleep(0.05)
        finally:
            watcher.kill()
            watcher.wait()


def an_update_asks_about_an_open_place(ctx: Context):
    """TOOL-105: a new plugin does not close a Studio whose place is only a file: the update stops before its
    download and names the choices."""
    place = ctx.rbx("setup", "--status", ok=None, timeout=60).get("installedAt")
    if not place:
        raise ScenarioSkip("ordinary Studio, whose plugin this is about, has not run here")
    plugin = Path(place)
    ctx.open_studio()
    ctx.luau("workspace:SetAttribute('Unsaved', 7)")
    artifact = {"url": "https://example.invalid/a", "sha256": "00"}
    systems = [f"{system}-{kind}" for system in ("linux", "macos", "windows") for kind in ("aarch64", "x86_64")]
    components = {system: {part: artifact for part in ("cli", "plugin", "extension")} for system in systems}
    ctx.write("release.json", json.dumps({"payload": {"schemaVersion": 1, "version": "99.0.0", "components": components}, "signature": RELEASE_SIGNATURE}))
    before = plugin.is_file() and plugin.read_bytes()
    refused = _run(ctx, "upd", "apply", "--component", "plugin", "--manifest", "release.json", env=_env(ctx, RENIUM_UPDATE_PUBLIC_KEY=RELEASE_KEY), ok=False, timeout=60)
    ctx.expect("--local-places save-and-close, leave-open or terminate" in refused.error, f"what the update says: {refused.error[:600]}")
    ctx.expect(ctx.luau("return workspace:GetAttribute('Unsaved')") == 7, "Studio is still open with what was not saved")
    ctx.expect((plugin.is_file() and plugin.read_bytes()) == before, f"the plugin at {plugin} is as it was")


SCENARIOS = [
    Scenario("TOOL-101", "a test goes on as its setup began it", "small", a_test_goes_on_as_its_setup_began_it),
    Scenario("TOOL-102", "a command whose Studio ends says so", "small", a_command_whose_studio_ends_says_so),
    Scenario("TOOL-104", "a turn in a Studio of its own", "small", a_turn_in_a_studio_of_its_own),
    Scenario("TOOL-103", "checks and watchers go as told", "small", checks_and_watchers_go_as_told, needs_studio=False),
    Scenario("TOOL-105", "an update asks about an open place", "small", an_update_asks_about_an_open_place),
]
