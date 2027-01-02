"""Turns in one Studio that leave something behind: a Play, or a copy of the
project whose work is kept (matrix/files.md, TOOL-611 on)."""

from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

from areas.lifecycle import NO_WINDOW
from run import RBX, Context, Scenario

MAIN = "src/ServerScriptService/Main.server.luau"


def a_turn_ends_with_its_play(ctx: Context):
    """TOOL-611: a Play that runs as its turn ends is stopped with it, and a turn waits for a Play that belongs to none."""
    ctx.open_studio()
    plays = lambda: ctx.rbx("l", "--server", "return game:GetService('RunService'):IsRunning()", ok=None, timeout=60).get("results") == [True]
    try:
        ctx.rbx("turn", "doors", "5", "play the doors", timeout=60)
        ctx.rbx("play", "-s", "--turn", "doors", timeout=300)
        ctx.expect(plays(), "the Play of the turn runs")
        ctx.rbx("turn", "doors", "-x", timeout=120)
        ctx.expect(not plays(), "no Play is left after the turn")
        ctx.rbx("play", "-s", timeout=300)
        late = ctx.rbx("turn", "doors", "5", "look at it", "-w", "2", ok=False, timeout=60)
        ctx.expect_in("did not become your turn", str(late), "a turn beside a Play of nobody's turn")
        ctx.expect(plays(), "the Play from before still runs")
        ctx.rbx("play", "-x", timeout=120)
        ctx.expect(ctx.rbx("turn", "doors", "5", "look at it", "-w", "20", timeout=60).get("yours"), "the turn comes after the Play")
    finally:
        ctx.rbx("turn", "doors", "-x", ok=None, timeout=120)
        ctx.rbx("play", "-x", ok=None, timeout=120)


def a_copy_works_in_the_studio_of_the_project(ctx: Context):
    """TOOL-612: a turn in a copy plays the copy's scripts in the Studio of the project, which takes what the project's
    files changed first and keeps its own scripts; --keep brings the work of the copy into the files and that Studio."""
    ctx.open_studio()
    env = dict(os.environ)
    env.pop("RENIUM_PLACE", None)

    def turn(*args: str, ok: bool = True) -> str:
        ran = subprocess.run([RBX, "turn", "lamps", *args], cwd=ctx.root, env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=400, creationflags=NO_WINDOW)
        ctx.log.append(f"# turn {args}: {ran.stdout[-1500:]}{ran.stderr[-1500:]}")
        ctx.expect((ran.returncode == 0) == ok, f"turn {args}: {ran.stdout[-800:]}{ran.stderr[-800:]}")
        return ran.stdout

    source = "return game.ServerScriptService.Main.Source"
    try:
        said = turn("--copy")
        copy = Path(json.loads(said)["copy"])
        ctx.expect((copy / MAIN).is_file() and not copy.samefile(ctx.root), f"the folder of the copy: {said}")
        (copy / MAIN).write_text("workspace:SetAttribute('Ran', 'copy')\n", encoding="utf-8", newline="\n")
        ctx.write("src/ReplicatedStorage/Unsent.luau", "return 'of the files'\n")
        result = "return workspace:GetAttribute('Ran') .. ' ' .. require(game.ReplicatedStorage.Unsent)"
        said = turn("5", "try it", "--copy", "--", RBX, "play", "-s", "--result", result, "--stop-after")
        ctx.expect_in("copy of the files", said, "what the Play ran")
        ctx.expect("copy" not in ctx.luau(source) and "copy" not in ctx.read(MAIN), "the project is as it was")
        turn("--keep")
        ctx.expect("copy" in ctx.read(MAIN), "the files of the project have it")
        ctx.expect("copy" in ctx.luau(source), "the Studio of the project has it")
    finally:
        subprocess.run([RBX, "turn", "lamps", "-x"], cwd=ctx.root, env=env, stdin=subprocess.DEVNULL, capture_output=True, timeout=120, creationflags=NO_WINDOW)


SCENARIOS = [
    Scenario("TOOL-611", "a turn ends with its Play", "small", a_turn_ends_with_its_play),
    Scenario("TOOL-612", "a copy works in the project's Studio", "small", a_copy_works_in_the_studio_of_the_project),
]
