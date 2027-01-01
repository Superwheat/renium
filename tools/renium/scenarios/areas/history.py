"""Studio's own undo, Git and shared sessions beside an open Studio
(matrix section I of scenarios/matrix/links.md)."""

from __future__ import annotations

import os
import subprocess
import time
from pathlib import Path

from run import HEADLESS, RBX, Context, Scenario

MAIN = "src/ServerScriptService/Main.server.luau"
NEW = "src/ReplicatedStorage/Shared/New.luau"
WORKSPACE = "instances/Workspace.renium"
SIGN = "workspace.Props.Sign.Value"
MAIN_SOURCE = "game.ServerScriptService.Main.Source"


def _offline(ctx: Context):
    ctx.open_studio()
    ctx.rbx("lof", ok=None, timeout=60)


def _until(ctx: Context, check, message, seconds: float = 60):
    """Asks until `check` answers with nothing that is missing."""
    deadline = time.monotonic() + seconds
    while missing := check():
        if time.monotonic() >= deadline:
            ctx.expect(False, f"{message}: {missing}")
        time.sleep(0.5)


def _sign(ctx: Context, value: str, cwd: Path | None = None):
    ctx.rbx("bs", "Workspace", "Props.Sign", "-p", "Value", "--str", value, cwd=cwd, timeout=60)


def _can_undo(ctx: Context):
    return ctx.luau("local can, name = game:GetService('ChangeHistoryService'):GetCanUndo() return can and name or ''")


def a_push_adds_no_undo_step(ctx: Context):
    """LINK-101: after a push of a script, a value and a new instance Studio's undo is still the
    person's own last step, and taking that back leaves what was pushed."""
    _offline(ctx)
    ctx.luau(
        "local mine = Instance.new('Folder') mine.Name = 'Mine' mine.Parent = workspace "
        "game:GetService('ChangeHistoryService'):SetWaypoint('Mine') return true"
    )
    # Studio keeps no steps without a window.
    last = "" if HEADLESS else "Mine"
    ctx.expect(_can_undo(ctx) == last, f"Studio's undo before the push: {_can_undo(ctx)}")
    ctx.write(MAIN, "return 101\n")
    _sign(ctx, "pushed 101")
    ctx.rbx("ba", "Workspace", "Props", "-n", "Added", "-c", "Folder", timeout=60)
    ctx.rbx("ps", MAIN, WORKSPACE, "--yes", timeout=120)
    ctx.expect(_can_undo(ctx) == last, f"Studio's undo after the push: {_can_undo(ctx)}")
    if not HEADLESS:
        ctx.luau("game:GetService('ChangeHistoryService'):Undo() return true")
    left = ctx.luau(f"return {{(workspace:FindFirstChild('Mine') == nil) == {str(not HEADLESS).lower()}, {SIGN}, workspace.Props:FindFirstChild('Added') ~= nil, {MAIN_SOURCE}}}")
    ctx.expect(left == [True, "pushed 101", True, "return 101\n"], f"after an undo in Studio: {left}")


TERRAIN = (
    "local voxels = workspace.Terrain:ReadVoxels(Region3.new(Vector3.new(-16, 0, -16), Vector3.new(16, 32, 16)), 4) "
    "local _, filled = workspace.Terrain:ReadVoxels(Region3.new(Vector3.new(-16, 0, -16), Vector3.new(16, 32, 16)), 4) "
    "local found = {} for x, plane in ipairs(voxels) do for y, row in ipairs(plane) do for z, material in ipairs(row) do "
    "found[#found + 1] = material.Name .. string.format('%.2f', filled[x][y][z]) end end end return table.concat(found, ' ')"
)


def _fill(ctx: Context, material: str):
    ctx.luau(f"workspace.Terrain:FillBlock(CFrame.new(0, 16, 0), Vector3.new(16, 16, 16), Enum.Material.{material}) game:GetService('ChangeHistoryService'):SetWaypoint('{material}') return true")


def a_push_puts_terrain_back(ctx: Context):
    """LINK-102: terrain painted, filled or cleared in Studio is as the files have it after a push of
    them, also where the push follows an undo in Studio."""
    _offline(ctx)
    _fill(ctx, "Grass")
    ctx.rbx("pl", timeout=120)
    wanted = ctx.luau(TERRAIN)
    ctx.expect_in("Grass1.00", wanted, "the terrain that was pulled")
    push = lambda: ctx.rbx("ps", WORKSPACE, "--yes", "--replace-studio", timeout=120)
    _fill(ctx, "Rock")
    ctx.expect(ctx.luau(TERRAIN) != wanted, "the paint changed nothing")
    push()
    ctx.expect(ctx.luau(TERRAIN) == wanted, "painted terrain stayed after the push")
    _fill(ctx, "Air")
    push()
    ctx.expect(ctx.luau(TERRAIN) == wanted, "cleared terrain stayed after the push")
    if HEADLESS:
        return
    ctx.luau("game:GetService('ChangeHistoryService'):Undo() return true")
    push()
    ctx.expect(ctx.luau(TERRAIN) == wanted, "the terrain differs after an undo in Studio and a push")


def an_undo_keeps_the_selection(ctx: Context):
    """LINK-103: taking a push back leaves selected in Studio what the person had selected."""
    _offline(ctx)
    before = ctx.luau(f"return {SIGN}")
    ctx.luau("game:GetService('Selection'):Set({workspace.Props.Crate}) return true")
    _sign(ctx, "pushed 103")
    ctx.rbx("ps", WORKSPACE, "--yes", timeout=120)
    ctx.rbx("rev", "--sync", "latest", "--apply-studio", timeout=120)
    ctx.expect(ctx.luau(f"return {SIGN}") == before, "the value came back")
    selected = ctx.luau("local all = {} for _, one in game:GetService('Selection'):Get() do all[#all + 1] = one:GetFullName() end return all")
    ctx.expect(selected == ["Workspace.Props.Crate"], f"selected after the undo: {selected}")


def _git(ctx: Context, *args: str) -> str:
    who = ["-c", "user.name=row", "-c", "user.email=row@example.com"]
    env = dict(os.environ, GIT_CONFIG_NOSYSTEM="1", PATH=str(Path(RBX).parent) + os.pathsep + os.environ.get("PATH", ""))
    ran = subprocess.run(["git", *who, *args], cwd=ctx.root, env=env, capture_output=True, text=True, encoding="utf-8", errors="replace", stdin=subprocess.DEVNULL, timeout=120)
    ctx.expect(ran.returncode == 0, f"git {' '.join(args)}: {ran.stdout}{ran.stderr}")
    return ran.stdout


def git_moves_reach_studio(ctx: Context):
    """LINK-104: under Live Sync a checkout, a merge of two branches, a stash with new files and its
    pop each bring Studio to what the files are then, and an edit made in Studio meanwhile stays."""
    ctx.open_studio()
    ctx.rbx("lon", "--wait", "60", timeout=200)

    def stands(main: str, sign: str, new: bool, reviewed: bool, after: str, changed: list | None = None):
        wanted = [main, sign, new, reviewed]
        in_studio = f"return {{{MAIN_SOURCE}, {SIGN}, game.ReplicatedStorage.Shared:FindFirstChild('New') ~= nil, workspace.Props.Sign:GetAttribute('Reviewed') == true}}"

        def differs():
            studio = ctx.luau(in_studio)
            value = ctx.rbx("bg", "Workspace", "Props.Sign", "Value", ok=None, timeout=60).json
            files = [ctx.read(MAIN), value, (ctx.root / NEW).is_file()]
            return [] if studio == wanted and files == wanted[:3] else (studio, files)

        _until(ctx, differs, f"after {after}")
        ctx.rbx("lst", "--wait", "60", timeout=120)
        ctx.expect(not differs(), f"{after} did not last: {differs()}")
        left = _git(ctx, "status", "--porcelain").split()[1::2]
        ctx.expect(changed is None or left == changed, f"{after} left these files changed: {left}")

    # The first pull takes the ids that Studio gave every service.
    ctx.rbx("pl", timeout=120)
    _git(ctx, "init", "-q", "-b", "main")
    ctx.rbx("vci", timeout=60)
    _sign(ctx, "base")
    ctx.write(MAIN, "return 'base'\n")
    stands("return 'base'\n", "base", False, False, "the first edits")
    _git(ctx, "add", "-A")
    _git(ctx, "commit", "-qm", "base")
    _git(ctx, "checkout", "-q", "-b", "other")
    _sign(ctx, "other")
    ctx.write(MAIN, "return 'other'\n")
    ctx.write(NEW, "return 'new'\n")
    stands("return 'other'\n", "other", True, False, "the edits of the branch")
    _git(ctx, "add", "-A")
    _git(ctx, "commit", "-qm", "other")
    _git(ctx, "checkout", "-q", "main")
    stands("return 'base'\n", "base", False, False, "the checkout", [])
    ctx.rbx("bs", "Workspace", "Props.Sign", "-p", "Reviewed", "--scope", "attribute", "--bool", "true", timeout=60)
    stands("return 'base'\n", "base", False, True, "the edit of main")
    _git(ctx, "commit", "-qam", "main")
    _git(ctx, "merge", "-q", "--no-edit", "other")
    stands("return 'other'\n", "other", True, True, "the merge", [])
    # A script that came back has a new id in Studio.
    ctx.rbx("pl", timeout=120)
    _git(ctx, "commit", "-qam", "ids", "--allow-empty")

    ctx.write(MAIN, "return 'stashed'\n")
    late = ctx.write("src/ReplicatedStorage/Shared/Late.luau", "return 'late'\n")
    stands("return 'stashed'\n", "other", True, True, "the edits to stash")
    _git(ctx, "stash", "-q", "-u")
    stands("return 'other'\n", "other", True, True, "the stash", [])
    ctx.expect(ctx.luau("return game.ReplicatedStorage.Shared:FindFirstChild('Late') == nil"), "a stashed new script stayed in Studio")
    ctx.luau(f"{SIGN} = 'studio' return true")
    stands("return 'other'\n", "studio", True, True, "the edit in Studio", [WORKSPACE])
    _git(ctx, "stash", "pop", "-q")
    stands("return 'stashed'\n", "studio", True, True, "the pop")
    ctx.expect(late.read_text(encoding="utf-8") == "return 'late'\n", "the stashed new script is back")
    ctx.expect(ctx.luau("return game.ReplicatedStorage.Shared.Late.Source") == "return 'late'\n", "the stashed new script is back in Studio")


def a_shared_session_reaches_studio(ctx: Context):
    """LINK-105: what a guest of a shared project edits is in the host's Studio under Live Sync, and
    what the host edits in Studio is in the guest's files."""
    ctx.open_studio()
    ctx.rbx("lon", "--wait", "60", timeout=200)
    guest = ctx.root / "guest"
    collab = lambda *args, **rest: ctx.rbx("collab", *args, **{"timeout": 90, **rest})
    try:
        invite = collab("start", "--local", "--name", "host", "-r", str(ctx.root)).get("invite")
        collab("join", str(invite), "--name", "guest", "-r", str(guest))
        _until(ctx, lambda: collab("status", cwd=guest, ok=None).get("ready") is not True, "the guest never stood")
        (guest / MAIN).write_text("return 'guest'\n", encoding="utf-8", newline="\n")
        (guest / NEW).write_text("return 'new'\n", encoding="utf-8", newline="\n")
        _sign(ctx, "guest", cwd=guest)
        new = "(game.ReplicatedStorage.Shared:FindFirstChild('New') or {Source = ''}).Source"
        wanted = ["return 'guest'\n", "guest", "return 'new'\n"]
        found = lambda: ctx.luau(f"return {{{MAIN_SOURCE}, {SIGN}, {new}}}")
        _until(ctx, lambda: None if (now := found()) == wanted else now, "the guest's edits in Studio")
        ctx.luau(f"{SIGN} = 'studio' game:GetService('ScriptEditorService'):UpdateSourceAsync(game.ServerScriptService.Main, function() return 'return 1\\n' end) return true")
        value = lambda: ctx.rbx("bg", "Workspace", "Props.Sign", "Value", cwd=guest, ok=None, timeout=60).json
        theirs = lambda: [(guest / MAIN).read_text(encoding="utf-8"), value()]
        _until(ctx, lambda: None if (now := theirs()) == ["return 1\n", "studio"] else now, "Studio's edits at the guest")
    finally:
        for root in (guest, ctx.root):
            if root.is_dir():
                collab("stop", cwd=root, ok=None)


SCENARIOS = [
    Scenario("LINK-101", "a push adds no undo step", "small", a_push_adds_no_undo_step),
    Scenario("LINK-102", "a push puts terrain back", "small", a_push_puts_terrain_back),
    Scenario("LINK-103", "an undo keeps the selection", "small", an_undo_keeps_the_selection),
    Scenario("LINK-104", "Git moves reach Studio under Live Sync", "small", git_moves_reach_studio),
    Scenario("LINK-105", "a shared session reaches Studio", "small", a_shared_session_reaches_studio),
]
