"""Pictures and films that answer a question: does it still look the same, how does it look on weaker devices,
what does a closed window show, what happened after an event; and tests that save, measure and walk
(matrix/files.md, LOOK and TOOL rows)."""

from __future__ import annotations

import struct
import time
from pathlib import Path

from run import Context, Scenario

BLOCK = (
    "local m = Instance.new('Model') m.Name = 'Shown' "
    "for i, at in { Vector3.new(0, 503, 0), Vector3.new(8, 503, 0) } do local p = Instance.new('Part') p.Name = 'P' .. i p.Anchored = true "
    "p.Size = Vector3.new(6, 6, 6) p.Position = at p.Color = Color3.new(1, 0, 0) p.Parent = m end "
    "local g = Instance.new('Part') g.Name = 'Under' g.Anchored = true g.Size = Vector3.new(60, 2, 60) g.Position = Vector3.new(0, 499, 0) g.Parent = m "
    "m.Parent = workspace return true"
)
WINDOW = (
    "local s = Instance.new('ScreenGui') s.Name = 'Shop' s.Enabled = false s.Parent = game.StarterGui "
    "local f = Instance.new('Frame') f.Name = 'Panel' f.Size = UDim2.fromOffset(400, 300) f.Position = UDim2.fromOffset(100, 100) f.Parent = s "
    "local t = Instance.new('TextLabel') t.Name = 'Title' t.Text = 'Shop' t.TextSize = 24 t.Size = UDim2.fromOffset(300, 40) t.Position = UDim2.fromOffset(50, 20) t.Parent = f return true"
)


def _size(path: Path) -> tuple[int, int]:
    """Width and height of a PNG, from its header."""
    head = path.read_bytes()[:24]
    assert head[:8] == b"\x89PNG\r\n\x1a\n", f"{path} is no PNG"
    return struct.unpack(">II", head[16:24])


def _played(ctx: Context, *args: str):
    if not ctx.studio_open:
        ctx.open_studio()
    return ctx.rbx("play", "-s", *args, timeout=300)


def _stop(ctx: Context):
    ctx.rbx("play", "-x", ok=None, timeout=120)


def still_looks_the_same(ctx: Context):
    """LOOK-001: sc --same-as looks again from where a picture was taken, says that nothing changed, and names
    the part that did after one was moved."""
    ctx.open_studio()
    ctx.luau(BLOCK)
    before = ctx.root / "before.png"
    ctx.rbx("sc", "--look-at", "Workspace.Shown", "--level", "3", "-o", str(before), timeout=120)
    same = ctx.rbx("sc", "--same-as", str(before), timeout=180)
    ctx.expect(same.get("same") is True, f"nothing changed: {same.json}")
    ctx.luau("workspace.Shown.P2.Color = Color3.new(0, 0, 1) return true")
    other = ctx.rbx("sc", "--same-as", str(before), timeout=180)
    ctx.expect(other.get("same") is not True and "P2" in str(other.get("differs")) and Path(str(other.get("path"))).is_file(), f"P2 is blue now: {other.json}")


def levels_side_by_side(ctx: Context):
    """LOOK-002: --levels shows a view at several graphics levels in one picture and leaves Studio's own level."""
    ctx.open_studio()
    ctx.luau(BLOCK)
    level = "return settings().Rendering.EditQualityLevel.Name"
    before = ctx.luau(level)
    sheet = ctx.root / "levels.png"
    shown = ctx.rbx("sc", "--look-at", "Workspace.Shown", "--levels", "1,21", "-o", str(sheet), timeout=240)
    ctx.expect(shown.get("levels") == [1, 21] and sheet.stat().st_size > 5_000, f"--levels: {shown.json}")
    ctx.expect(ctx.luau(level) == before, f"the level before {before}, after {ctx.luau(level)}")
    ctx.expect(ctx.rbx("sc", "--level", "22", ok=False, timeout=60).code != 0, "--level 22")


def picture_in_a_given_size(ctx: Context):
    """LOOK-003: --size makes a picture of exactly that size, --crop shows a part of it."""
    ctx.open_studio()
    ctx.luau(BLOCK)
    for size in ("512x512", "1920x1080"):
        picture = ctx.root / f"{size}.png"
        ctx.rbx("sc", "--look-at", "Workspace.Shown", "--size", size, "-o", str(picture), timeout=120)
        ctx.expect("x".join(map(str, _size(picture))) == size, f"--size {size} made {_size(picture)}")
    whole, part = ctx.root / "whole.png", ctx.root / "part.png"
    ctx.rbx("sc", "--look-at", "Workspace.Shown", "-o", str(whole), timeout=120)
    ctx.rbx("sc", "--look-at", "Workspace.Shown", "--crop", "0.25,0,0.5,1", "-o", str(part), timeout=120)
    (wide, high), (cut, tall) = _size(whole), _size(part)
    ctx.expect(abs(cut / tall - wide / 2 / high) < 0.02, f"--crop of half the width: {(wide, high)} -> {(cut, tall)}")


def closed_window_shown(ctx: Context):
    """LOOK-004: --preview shows a closed screen in Edit with values of its own and leaves the place as it was."""
    ctx.open_studio()
    ctx.luau(WINDOW)
    shown = ctx.rbx("sc", "--preview", "StarterGui.Shop", "--preview-set", "Panel.Title.Text=Demo", timeout=120)
    ctx.expect(shown.get("path") and Path(shown.get("path")).is_file(), f"--preview: {shown.json}")
    state = ctx.luau("local s = game.StarterGui.Shop return { s.Enabled, s.Panel.Title.Text, #game.StarterGui:GetChildren() }")
    ctx.expect(state[:2] == [False, "Shop"], f"the screen itself is as before: {state}")
    ctx.expect_in("Nope", ctx.rbx("sc", "--preview", "StarterGui.Nope", ok=False, timeout=60).error, "a screen that is not there")


def moments_of_an_effect(ctx: Context):
    """LOOK-005: --run with --frames-ms shows moments after some Luau ran, side by side."""
    ctx.open_studio()
    ctx.luau(BLOCK)
    sheet = ctx.root / "moments.png"
    run = "for i = 1, 20 do workspace.Shown.P1.Position += Vector3.new(0, 0.5, 0) task.wait() end"
    shown = ctx.rbx("sc", "--look-at", "Workspace.Shown", "--run", run, "--frames-ms", "0,100,300", "-o", str(sheet), timeout=180)
    ctx.expect(sheet.stat().st_size > 5_000, f"--frames-ms: {shown.json}")
    ctx.expect(ctx.luau("return workspace.Shown.P1.Position.Y") > 505, "the Luau ran")


def film_from_an_event_on(ctx: Context):
    """LOOK-006: rs --when begins when its condition holds and re waits for it; one that never holds is told; rf
    puts two films side by side."""
    _played(ctx)
    try:
        films = []
        for name in ("a", "b"):
            film = ctx.root / f"{name}.mp4"
            ctx.rbx("l", "--server", "workspace:SetAttribute('Go', nil) return true", timeout=60)
            ctx.rbx("rs", "--when", "workspace:GetAttribute('Go')", "--max-seconds", "2", "--fps", "20", "-o", str(film), timeout=120)
            time.sleep(2)
            ctx.rbx("l", "--server", "workspace:SetAttribute('Go', true) return true", timeout=60)
            ended = ctx.rbx("re", timeout=120)
            ctx.expect(1200 <= (ended.get("durationMs") or 0) <= 2800, f"two seconds from the event on: {ended.json}")
            films.append(str(film))
        both = ctx.rbx("rf", *films, "--at-ms", "0,500,1000", timeout=120)
        ctx.expect(Path(str(both.get("path"))).is_file(), f"side by side: {both.json}")
        ctx.rbx("rs", "--when", "workspace:GetAttribute('Never')", "--timeout", "3", timeout=120)
        never = ctx.rbx("re", ok=None, timeout=120)
        ctx.expect("Never" in never.stdout + never.stderr or "never" in never.stdout + never.stderr, f"a condition that never held: {never.json} {never.error[:300]}")
    finally:
        _stop(ctx)


def saves_of_a_test_are_a_copy(ctx: Context):
    """TOOL-009: test --saves copy lets the game save into a throwaway copy, --rejoin reads it back in a second
    session, --seed puts a save there first, and fresh starts over."""
    ctx.open_studio()
    game = "game:GetService('DataStoreService'):GetDataStore('Row')"
    kept = ctx.rbx("test", "--saves", "copy", "--result", f"{game}:SetAsync('k', 41) return ({game}:GetAsync('k'))", "--rejoin", f"return {game}:GetAsync('k') + 1", timeout=300)
    ctx.expect(kept.get("result") == 41 and kept.get("rejoined") == 42, f"--rejoin: {str(kept.json)[:800]}")
    ctx.expect(kept.pointer("/saves/changedKeys", 0) == 1, f"what it changed: {kept.get('saves')}")
    seeded = ctx.rbx("test", "--saves", "fresh", "--seed", 'Row/s={"Coins":7}', "--result", f"return {{ {game}:GetAsync('s').Coins, {game}:GetAsync('k') == nil }}", timeout=300)
    ctx.expect(seeded.get("result") == [7, True], f"--seed on a fresh copy: {str(seeded.json)[:800]}")


def variants_measured_in_turns(ctx: Context):
    """TOOL-010: perf --variant compares variants in one recording and leaves the first; --repeat names what every
    run leaves behind."""
    _played(ctx)
    try:
        off = "workspace:SetAttribute('Load', false) return function() workspace:SetAttribute('Load', true) end"
        told = ctx.rbx("perf", "-p", "1", "--seconds", "6", "--variant", "all", "", "--variant", "no load", off, timeout=180)
        ctx.expect("no load" in str(told.get("variants")) and (told.get("turns") or 0) >= 2, f"--variant: {str(told.json)[:800]}")
        grew = ctx.rbx("perf", "-p", "1", "--repeat", "100", "Instance.new('Folder', workspace).Name = 'LeftBehind'", timeout=180)
        ctx.expect("Folder" in str(grew.json) or "LeftBehind" in str(grew.json), f"--repeat: {str(grew.json)[:800]}")
    finally:
        _stop(ctx)


def way_planned_in_edit(ctx: Context):
    """TOOL-011: go without Play plans the way in Edit and moves nothing; in Play --through goes through what
    stands in the only way."""
    ctx.open_studio()
    ctx.luau(
        "local c = Instance.new('Folder') c.Name = 'Hall' local function part(name, size, at) local p = Instance.new('Part') p.Name = name p.Anchored = true p.Size = size p.Position = at p.Parent = c return p end "
        "part('Floor', Vector3.new(60, 2, 12), Vector3.new(300, 99, 0)) part('Left', Vector3.new(60, 30, 1), Vector3.new(300, 115, 6)) part('Right', Vector3.new(60, 30, 1), Vector3.new(300, 115, -6)) "
        "part('Gate', Vector3.new(1, 30, 11), Vector3.new(300, 115, 0)) part('Start', Vector3.new(4, 0.4, 4), Vector3.new(275, 100.2, 0)) part('Finish', Vector3.new(4, 0.4, 4), Vector3.new(325, 100.2, 0)) c.Parent = workspace return true"
    )
    blocked = ctx.rbx("go", "Hall.Start", "Hall.Finish", ok=None, timeout=120)
    ctx.expect("no way" in str(blocked.get("planned")) and blocked.get("problems") == 1, f"planned in Edit: {blocked.json} {blocked.error[:400]}")
    _played(ctx, "--at", "Workspace.Hall.Start")
    try:
        walked = ctx.rbx("go", "Hall.Finish", "-p", "1", "--through", "Workspace.Hall.Gate", timeout=120)
        ctx.expect("Hall.Finish" in str(walked.get("reached")), f"--through: {walked.json}")
        ctx.expect(ctx.rbx("l", "--server", "return workspace.Hall.Gate.CanCollide", timeout=60).get("results") == [True], "the gate is as before")
    finally:
        _stop(ctx)


def world_built_into_studio(ctx: Context):
    """TOOL-012: terrain --push builds a world from code into the files and Studio, props included."""
    ctx.open_studio()
    ctx.rbx("ba", "ServerStorage", "-n", "Pine", "-c", "Part", timeout=60)
    ctx.write("world.luau", (
        "return { size = 256, height = function(x, z) return math.noise(x / 60, z / 60, 3) * 6 + 10 end, surface = function() return 'Grass' end, "
        "props = { { copy = 'ServerStorage.Pine', into = 'Workspace.Pines', every = 40 } } }\n"
    ))
    built = ctx.rbx("terrain", "world.luau", "--push", timeout=300)
    there = ctx.luau(
        "local hit = workspace:Raycast(Vector3.new(20, 200, 20), Vector3.new(0, -400, 0), (function() local p = RaycastParams.new() p.FilterType = Enum.RaycastFilterType.Include p.FilterDescendantsInstances = { workspace.Terrain } return p end)()) "
        "return { hit and hit.Material.Name or 'nothing', #workspace.Pines:GetChildren() }"
    )
    ctx.expect(there[0] == "Grass" and there[1] >= 9, f"in Studio: {there}; terrain said {str(built.json)[:500]}")


FOLDER = (
    "local f = Instance.new('Folder') f.Name = 'Around' "
    "local function part(at, size, color, class) local p = Instance.new(class or 'Part') p.Anchored = true p.Position = at p.Size = size p.Color = color return p end "
    "local function thing(name, parts) local m = Instance.new('Model') m.Name = name for i, p in parts do p.Name = 'P' .. i p.Parent = m end m.Parent = f end "
    "local red, blue = Color3.new(1, 0, 0), Color3.new(0, 0, 1) "
    "thing('Good', { part(Vector3.new(0, 503, 0), Vector3.new(4, 4, 4), red) }) "
    "thing('Flat', { part(Vector3.new(30, 503, 0), Vector3.new(4, 4, 4), red), part(Vector3.new(32, 503, 0), Vector3.new(4, 4, 4), blue) }) "
    "thing('Loose', { part(Vector3.new(60, 503, 0), Vector3.new(4, 4, 4), red), part(Vector3.new(60, 509, 0), Vector3.new(2, 2, 2), blue) }) "
    "thing('Bare', { part(Vector3.new(90, 503, 0), Vector3.new(4, 4, 4), red, 'MeshPart') }) "
    "f.Parent = workspace return true"
)


def from_every_side(ctx: Context):
    """LOOK-007: sc --look-at --around shows all things of a folder in one picture and names what flickers and
    what touches nothing, not the thing that is right, beside a MeshPart without a mesh too."""
    ctx.open_studio()
    ctx.luau(FOLDER)
    sheet = ctx.root / "around.png"
    shown = ctx.rbx("sc", "--look-at", "Workspace.Around", "--around", "-o", str(sheet), timeout=180)
    wrong = str(shown.get("looksWrong"))
    ctx.expect("Flat" in wrong and "flicker" in wrong, f"two faces in one plane: {shown.json}")
    ctx.expect("Loose" in wrong, f"the loose part: {shown.json}")
    ctx.expect("Good" not in wrong and "could not judge" not in wrong, f"no other note: {shown.json}")
    width, height = _size(sheet)
    ctx.expect(width > 400 and height > 400, f"a picture of {width} x {height}")
    alone = ctx.root / "alone.png"
    single = ctx.rbx("sc", "--look-at", "Workspace.Around.Good", "--around", "-o", str(alone), timeout=120)
    noted = str(single.get("looksWrong"))
    ctx.expect(alone.is_file() and not any(word in noted for word in ("flicker", "touch", "could not judge")), f"a thing that is right: {single.json}")


def places_of_a_running_game(ctx: Context):
    """LOOK-008: sc --visit takes a picture of each place, by path, attribute and tag, puts the player back and
    names the one that is not in this game; go takes such a name too."""
    ctx.open_studio()
    ctx.luau(
        "for i, name in { 'LabRoom', 'ShopRoom' } do local m = Instance.new('Model') m.Name = name for k, at in { Vector3.new(0, 0, 0), Vector3.new(0, 4, 6) } do "
        "local p = Instance.new('Part') p.Anchored = true p.Size = if k == 1 then Vector3.new(24, 1, 24) else Vector3.new(6, 6, 1) p.Position = Vector3.new(i * 120, 20, 0) + at p.Parent = m end m.Parent = workspace end "
        "workspace.LabRoom:SetAttribute('Kind', 'lab') game:GetService('CollectionService'):AddTag(workspace.ShopRoom, 'Shop') return true"
    )
    _played(ctx)
    where = "local p = game.Players.LocalPlayer.Character:GetPivot().Position return { p.X, p.Z }"
    try:
        before = ctx.rbx("lc", where, "1", timeout=60).get("results")[0]
        sheet = ctx.root / "places.png"
        shown = ctx.rbx("sc", "-p", "1", "--visit", "@Kind=lab", "tag:Shop", "Workspace.Nowhere", "-o", str(sheet), ok=None, timeout=180)
        ctx.expect(sheet.is_file() and _size(sheet)[0] > 400, f"one picture: {shown.json}")
        told = str(shown.json)
        ctx.expect("LabRoom" in told and "ShopRoom" in told and "Nowhere" in str(shown.get("missing")), f"both places, and the missing one: {told[:900]}")
        after = ctx.rbx("lc", where, "1", timeout=60).get("results")[0]
        ctx.expect(all(abs(one - other) < 3 for one, other in zip(before, after)), f"the player is back: {before} {after}")
        ctx.rbx("go", "tag:Shop", "--tp", timeout=120)
        there = ctx.rbx("lc", where, "1", timeout=60).get("results")[0]
        ctx.expect(abs(there[0] - 240) < 20, f"go by a tag: {there}")
    finally:
        _stop(ctx)


SCENARIOS = [
    Scenario("LOOK-001", "still looks the same", "small", still_looks_the_same),
    Scenario("LOOK-002", "levels side by side", "small", levels_side_by_side),
    Scenario("LOOK-003", "picture in a given size", "small", picture_in_a_given_size),
    Scenario("LOOK-004", "closed window shown", "small", closed_window_shown),
    Scenario("LOOK-005", "moments of an effect", "small", moments_of_an_effect),
    Scenario("LOOK-006", "film from an event on", "small", film_from_an_event_on),
    Scenario("LOOK-007", "from every side", "small", from_every_side),
    Scenario("LOOK-008", "places of a running game", "small", places_of_a_running_game),
    Scenario("TOOL-009", "saves of a test are a copy", "small", saves_of_a_test_are_a_copy),
    Scenario("TOOL-010", "variants measured in turns", "small", variants_measured_in_turns),
    Scenario("TOOL-011", "way planned in Edit", "small", way_planned_in_edit),
    Scenario("TOOL-012", "world built into Studio", "small", world_built_into_studio),
]
