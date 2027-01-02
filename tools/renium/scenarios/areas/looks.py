"""Pictures and films that answer a question: does it still look the same, how does it look on weaker devices,
what does a closed window show, what happened after an event; and tests that save, measure and walk
(matrix/files.md, LOOK and TOOL rows)."""

from __future__ import annotations

import re
import struct
import time
import zlib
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
    ctx.expect(shown.get("width") is None and shown.get("clickAs") is None, f"the size of one picture is not told as that of both: {shown.json}")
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


def _pixels(path: Path) -> list[list[tuple[int, int, int]]]:
    """The rows of a small PNG, each pixel as red, green and blue."""
    data, at, packed = path.read_bytes(), 8, b""
    width, height = _size(path)
    channels = {2: 3, 6: 4}[data[25]]
    while at < len(data):
        length, kind = struct.unpack(">I4s", data[at : at + 8])
        packed += data[at + 8 : at + 8 + length] if kind == b"IDAT" else b""
        at += length + 12
    raw, wide, above, rows = zlib.decompress(packed), width * channels, bytearray(width * channels), []
    for y in range(height):
        start = y * (wide + 1)
        how, line = raw[start], bytearray(raw[start + 1 : start + 1 + wide])
        for x in range(wide):
            left, up, corner = (line[x - channels] if x >= channels else 0), above[x], (above[x - channels] if x >= channels else 0)
            if how == 4:
                guess = left + up - corner
                near = sorted((abs(guess - value), order, value) for order, value in enumerate((left, up, corner)))[0][2]
            else:
                near = (0, left, up, (left + up) // 2)[how]
            line[x] = (line[x] + near) & 255
        rows.append([tuple(line[x : x + 3]) for x in range(0, wide, channels)])
        above = line
    return rows


def _red(pixel) -> bool:
    return pixel[0] > 90 and pixel[0] > 1.3 * max(pixel[1], pixel[2])


def _blue(pixel) -> bool:
    return pixel[2] > 90 and pixel[2] > 1.3 * max(pixel[0], pixel[1])


SIGN = (
    "local p = Instance.new('Part') p.Name = 'Sign' p.Anchored = true p.Size = Vector3.new(10, 10, 1) p.Position = Vector3.new(0, 503, 0) "
    "p.Material = Enum.Material.Neon p.Color = Color3.new(1, 0, 0) p.Parent = workspace return true"
)


def states_of_one_view(ctx: Context):
    """LOOK-101: sc --states brings the game into one state after the other, puts the pictures on one sheet and
    each into a file of its own, at every level asked for, and the last state stays; a state without a name is
    refused."""
    ctx.open_studio()
    ctx.luau(SIGN)
    color = "workspace.Sign.Color = Color3.new({})".format
    shots = ctx.root / "states"
    shown = ctx.rbx(
        "sc", "--from", "0,503,20", "--look-at", "0,503,0", "--size", "120x90", "--levels", "1,21",
        "--states", f"warm={color('1, 0, 0')}", f"cold={color('0, 0, 1')}", "-o", str(shots), timeout=240,
    )
    names = sorted(path.name for path in shots.iterdir())
    ctx.expect(names == ["all1.png", "cold 1.png", "cold 21.png", "warm 1.png", "warm 21.png"], f"a file for each: {names}, {shown.json}")
    for name, right in (("warm 1", _red), ("warm 21", _red), ("cold 1", _blue), ("cold 21", _blue)):
        middle = _pixels(shots / f"{name}.png")[45][60]
        ctx.expect(right(middle), f"{name} shows {middle}")
    ctx.expect(ctx.luau("return workspace.Sign.Color.B") == 1, "the last state stays")
    ctx.expect_in("--states takes a name", ctx.rbx("sc", "--states", "workspace.Sign.Color = Color3.new()", ok=False, timeout=60).error, "no name")


def how_much_a_picture_shows(ctx: Context):
    """LOOK-102: --fov is the height a picture shows, also in one wider than Studio's window, and --level draws
    it at that level; neither stays."""
    ctx.open_studio()
    ctx.luau(SIGN)
    camera = "local c = workspace.CurrentCamera return { c.FieldOfView, settings().Rendering.EditQualityLevel.Name }"
    before = ctx.luau(camera)
    for size in ("120x120", "480x120"):
        picture = ctx.root / f"{size}.png"
        ctx.rbx("sc", "--from", "0,503,20.5", "--look-at", "0,503,0", "--fov", "53.13", "--level", "3", "--size", size, "-o", str(picture), timeout=120)
        rows = _pixels(picture)
        high = sum(_red(row[len(row) // 2]) for row in rows)
        ctx.expect(56 <= high <= 64, f"half the height at 53.13 degrees in {size}: {high} of 120 rows")
    narrow = ctx.root / "narrow.png"
    ctx.rbx("sc", "--look-at", "Workspace.Sign", "--size", "80x320", "-o", str(narrow), timeout=120)
    across = _pixels(narrow)[160]
    ctx.expect(_red(across[40]) and not _red(across[1]) and not _red(across[-2]), f"all of a thing in a narrow picture: {across[1]} {across[40]} {across[-2]}")
    ctx.expect(ctx.luau(camera) == before, f"the camera and the level as before: {before} {ctx.luau(camera)}")


def dark_places_and_eyes(ctx: Context):
    """LOOK-103: --lit lights a dark place for its picture alone, and --from spawn looks from the eyes of a player
    who stands on the spawn."""
    ctx.open_studio()
    ctx.luau(
        "local l = game.Lighting l.ClockTime = 0 l.Brightness = 0 l.Ambient = Color3.new() l.OutdoorAmbient = Color3.new() l.EnvironmentDiffuseScale = 0 l.EnvironmentSpecularScale = 0 l.ExposureCompensation = -3 "
        "local m = Instance.new('Model') m.Name = 'Cave' for _, at in { Vector3.new(0, 20, 0), Vector3.new(0, -20, 0), Vector3.new(20, 0, 0), Vector3.new(-20, 0, 0), Vector3.new(0, 0, 20), Vector3.new(0, 0, -20) } do "
        "local p = Instance.new('Part') p.Anchored = true p.Size = Vector3.new(40, 40, 40) - Vector3.new(math.abs(at.X), math.abs(at.Y), math.abs(at.Z)) * 1.9 p.Position = at + Vector3.new(0, 603, 0) p.Color = Color3.new(1, 1, 1) p.Parent = m end m.Parent = workspace "
        "for _, s in workspace:GetDescendants() do if s:IsA('SpawnLocation') then s:Destroy() end end local s = Instance.new('SpawnLocation') s.Anchored = true s.Position = Vector3.new(200, 300, 0) s.Size = Vector3.new(8, 1, 8) s.Parent = workspace return true"
    )
    light = "local l = game.Lighting return { l.ClockTime, l.Brightness, l.Ambient.R, l.ExposureCompensation, #l:GetChildren() }"
    before, bright = ctx.luau(light), []
    for name, more in (("dark", ()), ("lit", ("--lit",))):
        picture = ctx.root / f"{name}.png"
        ctx.rbx("sc", "--from", "0,603,-10", "--look-at", "0,603,10", *more, "--size", "60x60", "-o", str(picture), timeout=120)
        rows = _pixels(picture)
        bright.append(sum(sum(pixel) for row in rows for pixel in row) / (3 * 60 * 60))
    ctx.expect(bright[0] < 60 < bright[0] + 60 < bright[1], f"brightness of 255 without and with --lit: {bright}")
    ctx.expect(ctx.luau(light) == before, f"the light as before: {before} {ctx.luau(light)}")
    eyes = ctx.rbx("sc", "--from", "spawn", "-o", str(ctx.root / "eyes.png"), timeout=120).pointer("/view/from")
    ctx.expect(abs(eyes[0] - 200) < 3 and 303 < eyes[1] < 308 and abs(eyes[2]) < 3, f"a player's eyes on the spawn: {eyes}")
    ctx.luau("local s = workspace:FindFirstChildWhichIsA('SpawnLocation', true):Clone() s.Name = 'Second' s.Position = Vector3.new(30, 600, 0) s.Parent = workspace return true")
    near = ctx.rbx("sc", "--from", "spawn", "--look-at", "0,603,0", "-o", str(ctx.root / "near.png"), timeout=120)
    ctx.expect(abs(near.pointer("/view/from")[0] - 30) < 3 and "Workspace.Second, the nearest of 2 spawns" in str(near.json), f"the spawn beside what it looks at: {near.json}")


def map_judged_and_set_down(ctx: Context):
    """LOOK-104: sc --look-at a map names the thing that floats, and bs --ground --push sets it down with what
    stands on it, in Studio and in the files."""
    ctx.open_studio()
    ctx.luau(
        "local m = Instance.new('Folder') m.Name = 'Map' local function part(name, size, at, into) local p = Instance.new('Part') p.Name = name p.Anchored = true p.Size = size p.Position = at p.Parent = into return p end "
        "part('Ground', Vector3.new(120, 4, 120), Vector3.new(0, 498, 0), m) local t = Instance.new('Model') t.Name = 'Table' part('Top', Vector3.new(8, 4, 8), Vector3.new(0, 505, 0), t) t.Parent = m "
        "part('Cup', Vector3.new(1, 1, 1), Vector3.new(0, 507.5, 0), m) part('Rock', Vector3.new(4, 4, 4), Vector3.new(30, 502, 0), m) m.Parent = workspace return true"
    )
    first = str(ctx.rbx("sc", "--look-at", "Workspace.Map", "-o", str(ctx.root / "map.png"), timeout=120).get("looksWrong"))
    ctx.expect("Table" in first and "floats 3.0 studs above" in first and "Rock" not in first, f"what floats: {first}")
    ctx.rbx("pull", timeout=120)
    ctx.rbx("bs", "Workspace.Map.Table", "--ground", "--push", timeout=120)
    down = ctx.luau("local m = workspace.Map return { m.Table.Top.Position.Y, m.Cup.Position.Y, m.Rock.Position.Y }")
    ctx.expect([round(y, 2) for y in down] == [502, 504.5, 502], f"the table on the ground, the cup on it: {down}")
    again = str(ctx.rbx("sc", "--look-at", "Workspace.Map", "-o", str(ctx.root / "map2.png"), timeout=120).get("looksWrong"))
    ctx.expect("floats" not in again, f"nothing floats now: {again}")


WALK = (
    "local q = Instance.new('KeyframeSequence') q.Name = 'Walk' q.Loop = true local function key(at, turn) local k = Instance.new('Keyframe') k.Time = at local function pose(name, into, by) local p = Instance.new('Pose') p.Name = name p.CFrame = by or CFrame.new() p.Parent = into return p end "
    "local root = pose('HumanoidRootPart', k) local low = pose('LowerTorso', root) for i, side in { 'Left', 'Right' } do local up = pose(side .. 'UpperLeg', low, CFrame.Angles(math.rad(if i == 1 then turn else -turn), 0, 0)) pose(side .. 'LowerLeg', up) end k.Parent = q end "
    "key(0, 30) key(0.5, -30) key(1, {end}) for name, at in { Step = 0, Hit = 0.5 } do local m = Instance.new('KeyframeMarker') m.Name = name for _, k in q:GetChildren() do if k.Time == at then m.Parent = k end end end q.Parent = game.ServerStorage return true"
)


def animation_as_poses(ctx: Context):
    """LOOK-105: --play shows an animation that was never uploaded as poses of a plain R15 rig, tells its length
    and says when its loop jumps, and nothing of the rig stays; with --frames-ms it starts over at the first moment."""
    ctx.open_studio()
    count = "return #workspace:GetChildren()"
    for end, jumps in ((30, False), (-60, True)):
        ctx.luau("local w = game.ServerStorage:FindFirstChild('Walk') if w then w:Destroy() end " + WALK.replace("{end}", str(end)))
        before = ctx.luau(count)
        shown = ctx.rbx("sc", "--look-at", "R15", "--play", "ServerStorage.Walk", "-o", str(ctx.root / f"walk{end}.png"), timeout=180)
        width, height = _size(ctx.root / f"walk{end}.png")
        ctx.expect(width > 400 and height > 200 and shown.get("motion"), f"poses: {(width, height)} {str(shown.json)[:800]}")
        ctx.expect("Step 0.00" in str(shown.get("motion")) and re.search(r"Step 0\.00.*Hit 0\.50", str(shown.get("motion"))), f"its markers in their order: {shown.get('motion')}")
        wrong = str(shown.get("looksWrong"))
        ctx.expect(("loop" in wrong) == jumps, f"a loop that ends at {end} degrees: {wrong}")
        ctx.expect(ctx.luau(count) == before, "nothing of it stays in Workspace")
    # After a second the legs change sides and stay so: only an animation that starts with the first picture shows both.
    snap = WALK.replace("'Walk'", "'Snap'").replace("q.Loop = true", "q.Loop = false").replace("key(0.5, -30) key(1, {end})", "key(1, 60) key(1.05, -60) key(4, -60)").replace("key(0, 30)", "key(0, 60)")
    ctx.luau(snap)
    sheet = ctx.root / "snap.png"
    ctx.rbx("sc", "--look-at", "R15", "--play", "ServerStorage.Snap", "--frames-ms", "100,1800", "-o", str(sheet), timeout=180)
    rows = _pixels(sheet)
    half = len(rows[0]) // 2
    other = sum(max(abs(a - b) for a, b in zip(row[x], row[x + half])) > 40 for row in rows for x in range(half)) / (half * len(rows))
    ctx.expect(other > 0.01, f"share of the picture {_size(sheet)} that differs between its moments: {other:.4f}")


def panel_of_a_plugin(ctx: Context):
    """LOOK-601: sc --preview PluginGuiService.TITLE shows the panel of a plugin as it stands, and leaves it open and
    nothing of its copy behind."""
    ctx.open_studio()
    ctx.luau("""local panel = plugin:CreateDockWidgetPluginGuiAsync("RowPanel", DockWidgetPluginGuiInfo.new(Enum.InitialDockState.Float, true, true, 300, 200, 200, 100))
        panel.Name = "RowPanel" panel.Title = "Row" local full = Instance.new("Frame") full.Name = "Full" full.Size = UDim2.fromScale(1, 1) full.BorderSizePixel = 0 full.BackgroundColor3 = Color3.new(1, 0, 0) full.Parent = panel return true""")
    try:
        count = "return #game:GetService('CoreGui'):GetChildren()"
        before, picture = ctx.luau(count), ctx.root / "panel.png"
        ctx.rbx("sc", "--preview", "PluginGuiService.Row", "-o", str(picture), timeout=120)
        rows = _pixels(picture)
        red = sum(r > 200 and g < 60 and b < 60 for row in rows for r, g, b in row) / (len(rows) * len(rows[0]))
        ctx.expect(red > 0.015, f"share of the picture {_size(picture)} that is the panel: {red:.3f}")
        ctx.expect(ctx.luau(count) == before, "nothing of the copy stays")
    finally:
        ctx.luau("local panel = game:GetService('PluginGuiService'):FindFirstChild('RowPanel') if panel then panel:Destroy() end return true")


SCREEN = (
    "local s = Instance.new('ScreenGui') s.Name = 'Hud' s.ResetOnSpawn = false s.IgnoreGuiInset = true "
    "local function box(name, x, y, color) local f = Instance.new('TextButton') f.Name = name f.Text = '' f.BorderSizePixel = 0 f.AutoButtonColor = false f.BackgroundColor3 = color f.AnchorPoint = Vector2.new(x, y) f.Position = UDim2.fromScale(x, y) f.Size = UDim2.fromOffset(120, 80) f.Parent = s return f end "
    "box('Corner', 1, 1, Color3.new(1, 0, 0)) box('Left', 0, 1, Color3.new(0, 0, 1)) "
    "local late = Instance.new('ImageLabel') late.Name = 'Late' late.Image = 'rbxassetid://1' late.Size = UDim2.fromOffset(40, 40) late.Position = UDim2.fromScale(0.5, 0.2) late.Parent = s s.Parent = game.StarterGui "
    "local c = Instance.new('LocalScript') c.Name = 'Count' c.Source = [[script.Parent.Corner.Activated:Connect(function() script.Parent:SetAttribute('Hits', (script.Parent:GetAttribute('Hits') or 0) + 1) end)]] c.Parent = s return true"
)


def faults_of_a_character(ctx: Context):
    """LOOK-111: a look at a character names the limb that is Anchored, the part that is joined to nothing and a
    HipHeight that does not fit its legs, and nothing of the kind where it is built right."""
    ctx.open_studio()
    ctx.luau(
        "local m = game.Players:CreateHumanoidModelFromDescription(Instance.new('HumanoidDescription'), Enum.HumanoidRigType.R15) m.Name = 'Guard' m.HumanoidRootPart.Anchored = true m:PivotTo(CFrame.new(0, 500, 0)) m.Parent = workspace return true"
    )
    faults = ("LeftUpperArm is Anchored, so no animation moves it", "Hat is joined to nothing", "HipHeight")

    def told(name: str) -> str:
        return str(ctx.rbx("sc", "--look-at", "Workspace.Guard", "-o", str(ctx.root / f"{name}.png"), timeout=180).get("looksWrong"))

    good = told("good")
    ctx.expect(not any(fault in good for fault in faults), f"a character built right: {good}")
    ctx.luau(
        "local m = workspace.Guard m.LeftUpperArm.Anchored = true m.Humanoid.HipHeight += 2 local h = Instance.new('Part') h.Name = 'Hat' h.Size = Vector3.one h.Position = m.Head.Position + Vector3.yAxis h.Parent = m return true"
    )
    bad = told("bad")
    ctx.expect(all(fault in bad for fault in faults) and "floats" in bad, f"its three faults: {bad}")


def screen_of_a_player(ctx: Context):
    """LOOK-106: sc -p crops to a GUI path as answers print it, draws a border around one, leaves the interface
    out and does not wait for its pictures then, and a point read off a picture is clicked as it stands there."""
    ctx.open_studio()
    ctx.luau(SCREEN)
    _played(ctx)
    try:
        ctx.rbx("wait", "-p", "1", "Hud.Corner", timeout=60)
        player = ctx.rbx("lc", "return game.Players.LocalPlayer.Name", "1", timeout=60).get("results")[0]
        for path in ("Hud.Corner", f"Players.{player}.PlayerGui.Hud.Corner"):
            cut = ctx.root / "cut.png"
            ctx.rbx("sc", "-p", "1", "--crop", path, "-o", str(cut), timeout=120)
            rows = _pixels(cut)
            red = sum(_red(pixel) for row in rows for pixel in row) / (len(rows) * len(rows[0]))
            ctx.expect(red > 0.9 and abs(len(rows[0]) / len(rows) - 1.5) < 0.05, f"--crop {path}: {len(rows[0])} x {len(rows)}, {red:.0%} red")
        plain, marked, bare = (ctx.root / f"{name}.png" for name in ("plain", "marked", "bare"))
        corner = ("--crop", "0.5,0.5,0.5,0.5")
        whole = ctx.rbx("sc", "-p", "1", "-o", str(plain), timeout=120)
        ctx.rbx("sc", "-p", "1", "--annotate", "Hud.Left", "-o", str(marked), timeout=120)
        ctx.expect(plain.read_bytes() != marked.read_bytes() and _size(plain) == _size(marked), "a border is drawn")
        hidden = ctx.rbx("sc", "-p", "1", "--no-ui", "--wait-assets", "20", *corner, "-o", str(bare), timeout=120)
        ctx.expect(hidden.seconds < 15, f"--no-ui waited for pictures nobody sees: {hidden.seconds:.0f} s")
        ctx.expect(not any(_red(pixel) for pixel in _pixels(bare)[-5][-40:]), "the interface is not in it")
        ctx.expect(ctx.rbx("lc", "return game.Players.LocalPlayer.PlayerGui.Hud.Enabled", "1", timeout=60).get("results") == [True], "and is back")
        wide, high = _size(plain)
        ctx.rbx("inp", "-p", "1", "click", f"{480 - 20 * 480 // wide},{(high - 20) * 480 // wide}@480", timeout=60)
        hits = ctx.rbx("lc", "return game.Players.LocalPlayer.PlayerGui.Hud:GetAttribute('Hits')", "1", timeout=60).get("results")
        ctx.expect(hits == [1], f"a point of a copy 480 wide: {hits}, {whole.json}")
    finally:
        _stop(ctx)


def whole_screen_of_a_device(ctx: Context):
    """LOOK-107: a picture of a client on a device is all of its screen, however small Studio's window is; dev set
    with several devices and --shot has a picture of each; a size is a screen too; dev off ends it."""
    ctx.open_studio()
    ctx.luau(SCREEN)
    _played(ctx)
    try:
        ctx.rbx("wait", "-p", "1", "Hud.Corner", timeout=60)
        for name in ("iPhone SE", "iPad Pro 12.9-inch", "1920x1200", "4k"):
            device = ctx.rbx("dev", "set", name, ok=None, timeout=120)
            ctx.expect(device.ok, f"dev set {name}: {device.error[:500]}")
            picture = ctx.root / "device.png"
            shown = ctx.rbx("sc", "-p", "1", "-o", str(picture), timeout=120)
            screen = ctx.rbx("lc", "local s = workspace.CurrentCamera.ViewportSize return { s.X, s.Y }", "1", timeout=60).get("results")[0]
            wide, high = _size(picture)
            ctx.expect(abs(wide / high - screen[0] / screen[1]) < 0.02, f"{name}: a picture of {wide} x {high} of a screen of {screen}: {shown.json}")
            for at, right in (("0.97,0.97,0.02,0.02", _red), ("0.01,0.97,0.02,0.02", _blue)):
                cut = ctx.root / "corner.png"
                ctx.rbx("sc", "-p", "1", "--crop", at, "-o", str(cut), timeout=120)
                pixel = _pixels(cut)[0][0]
                ctx.expect(right(pixel), f"{name}: the corner at {at} is {pixel}")
        status = ctx.rbx("dev", "status", timeout=60)
        ctx.expect(status.get("simulating") is True and status.pointer("/viewport/width") == 3840, f"dev status: {status.json}")
        swept = ctx.rbx("dev", "set", "iPhone SE", "1440p", "off", "--shot", str(ctx.root / "devices.png"), timeout=180).get("devices") or []
        for entry in swept:
            (wide, high), viewport = _size(Path(entry["shot"])), entry["viewport"]
            ctx.expect(abs(wide / high - viewport["width"] / viewport["height"]) < 0.02, f"its picture is {wide} x {high}: {entry}")
        ctx.expect(len({entry["shot"] for entry in swept}) == 3, f"a picture of each: {swept}")
        off = ctx.rbx("dev", "off", timeout=60)
        ctx.expect(off.get("simulating") is False, f"dev off: {off.json}")
    finally:
        _stop(ctx)


def levels_that_stay(ctx: Context):
    """LOOK-108: the graphics level set for Play holds, a level next to the one before too, through a picture and
    a film of a given size, a far look takes the best level for itself alone, and
    one that Studio chooses is its choice again after a picture at another."""
    _played(ctx)
    try:
        shown = lambda: ctx.rbx("gfx", "-p", "1", timeout=60).pointer("/settings/play")
        ctx.rbx("gfx", "auto", "-p", "1", timeout=60)
        for words in (("--level", "3"), ("--size", "640x360")):
            ctx.rbx("sc", "-p", "1", *words, "-o", str(ctx.root / "own.png"), timeout=120)
            ctx.expect(shown() == 0, f"Studio goes on choosing after sc {words}: {shown()}")
        for level in (9, 8, 3, 4, 20, 21, 8):
            ctx.rbx("gfx", "set", "--play", str(level), "-p", "1", timeout=60)
            time.sleep(1.2)
            ctx.expect(shown() == level, f"gfx set --play {level} is {shown()} after a second")
        ctx.rbx("sc", "-p", "1", "--size", "640x360", "-o", str(ctx.root / "small.png"), timeout=120)
        ctx.expect(shown() == 8, f"after a picture of a given size: {shown()}")
        started = ctx.rbx("rs", "-p", "1", "--size", "640x360", "--max-seconds", "5", timeout=120)
        during = shown()
        time.sleep(1)
        film = ctx.rbx("re", "--no-review", timeout=120)
        ctx.expect(during == 8 and shown() == 8 and "8" in str(film.get("level")), f"during and after a film: {during} {shown()}, {started.json} {film.json}")
        ctx.rbx("l", "--server", "for i = 0, 1 do local p = Instance.new('Part') p.Name = 'End' .. i p.Anchored = true p.Size = Vector3.new(20, 20, 20) p.Position = Vector3.new(i * 4000, 100, 900) p.Parent = workspace:FindFirstChild('Long') or (function() local m = Instance.new('Model') m.Name = 'Long' m.Parent = workspace return m end)() end return true", timeout=60)
        time.sleep(1)
        far = ctx.rbx("sc", "-p", "1", "--look-at", "Workspace.Long", "-o", str(ctx.root / "far.png"), timeout=120)
        ctx.expect("level" in str(far.get("view")) and shown() == 8, f"a far look: {far.json}, the level after it {shown()}")
    finally:
        ctx.rbx("gfx", "restore", "-p", "1", ok=None, timeout=60)
        _stop(ctx)


def screen_beside_its_design(ctx: Context):
    """LOOK-109: a screen made from HTML has no difference to it, one that was moved is named with how far, and
    --language names the text that only one language cuts off."""
    ctx.open_studio()
    design = ctx.write("Shop.html", (
        "<div id='Shop' style='position:absolute;left:100px;top:80px;width:300px;height:200px;background:#204060'>"
        "<div id='Title' style='position:absolute;left:20px;top:20px;width:110px;height:30px;color:#ffffff;font-size:20px'>Buy</div></div>"
    ))
    ctx.rbx("mip", "StarterGui", "-m", str(design), "--push", timeout=120)
    names = ctx.luau("local t = {} for _, d in game.StarterGui:GetDescendants() do t[#t + 1] = d:GetFullName() .. ':' .. d.ClassName end return t")
    same = ctx.rbx("sc", "--preview", "StarterGui.Shop", "--like", str(design), timeout=120)
    ctx.expect(same.pointer("/design/checked") == 2 and same.pointer("/design/off") == [], f"just made from it: {same.json} {names}")
    ctx.luau("for _, d in game.StarterGui:GetDescendants() do if d.Name == 'Title' then d.Position += UDim2.fromOffset(37, 0) end end return true")
    moved = ctx.rbx("sc", "--preview", "StarterGui.Shop", "--like", str(design), timeout=120)
    # --like is exact to about a pixel: it takes up to two for no difference.
    ctx.expect(re.search(r"Title: 3[678] px too far right", str(moved.json)), f"37 px to the right: {moved.json}")
    ctx.luau(
        "local w = Instance.new('ScreenGui') w.Name = 'Words' local l = Instance.new('TextLabel') l.Name = 'Title' l.Text = 'Buy' l.TextSize = 24 l.Size = UDim2.fromOffset(110, 30) l.Position = UDim2.fromOffset(200, 200) l.Parent = w w.Parent = game.StarterGui "
        "local t = Instance.new('LocalizationTable') t.Name = 'Words' t.SourceLocaleId = 'en-us' t:SetEntries({ { Key = '', Source = 'Buy', Context = '', Example = '', Values = { de = 'Jetzt im Angebot kaufen' } } }) t.Parent = game.LocalizationService return true"
    )
    told = ctx.rbx("sc", "--preview", "StarterGui.Words", "--language", "de", timeout=120)
    ctx.expect("Title" in str(told.pointer("/languages/de")), f"--language de: {told.json}")


def a_screen_that_comes_to_rest(ctx: Context):
    """LOOK-110: sc waits until a screen that moves stands still, --no-settle takes it as it is, dev set --result
    measures a screen at rest, and --preview and --orientation go with it; --details tells all of the device."""
    ctx.open_studio()
    ctx.luau(
        "local s = Instance.new('ScreenGui') s.Name = 'Slide' s.ResetOnSpawn = false s.IgnoreGuiInset = true local f = Instance.new('Frame') f.Name = 'Cover' f.BorderSizePixel = 0 f.Size = UDim2.fromScale(0.8, 0.8) f.BackgroundColor3 = Color3.new(1, 0, 0) f.Parent = s "
        "local c = Instance.new('LocalScript') c.Source = [[local f = script.Parent.Cover script.Parent:GetAttributeChangedSignal('Go'):Connect(function() f.BackgroundColor3 = Color3.new(1, 0, 0) local began = os.clock() while os.clock() - began < 1 do f.Position = UDim2.fromOffset((os.clock() - began) * 60, 0) task.wait() end f.Position = UDim2.new() f.BackgroundColor3 = Color3.new(0, 0, 1) end)]] c.Parent = s s.Parent = game.StarterGui return true"
    )
    shown = ctx.rbx("dev", "set", "iPad 10th Generation", "off", "--preview", "StarterGui.Slide", "--shot", str(ctx.root / "closed.png"), timeout=120).get("devices") or []
    ctx.expect(len(shown) == 2 and all(_size(Path(entry["shot"]))[0] > 400 for entry in shown), f"the closed screen on each: {shown}")
    _played(ctx)
    try:
        ctx.rbx("wait", "-p", "1", "Slide.Cover", timeout=60)
        go = "local s = game.Players.LocalPlayer.PlayerGui.Slide s:SetAttribute('Go', os.clock()) return true"
        for words, right in (((), _blue), (("--no-settle",), _red)):
            picture = ctx.root / "rest.png"
            ctx.rbx("lc", go, "1", timeout=60)
            ctx.rbx("sc", "-p", "1", *words, "--size", "64x36", "-o", str(picture), timeout=60)
            pixel = _pixels(picture)[18][32]
            ctx.expect(right(pixel), f"sc {' '.join(words)}: {pixel}")
            time.sleep(1.5)
        told = ctx.rbx("dev", "set", "iPad 10th Generation", "--orientation", "portrait", "--details", "--result", "local s = workspace.CurrentCamera.ViewportSize return s.Y > s.X", timeout=120)
        ctx.expect("True" in str(told.json) and "Portrait" in str(told.json) and len(str(told.json)) > 500, f"--orientation, --details and --result: {told.json}")
        ctx.rbx("dev", "off", timeout=60)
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
    Scenario("LOOK-101", "states of one view", "small", states_of_one_view),
    Scenario("LOOK-102", "how much a picture shows", "small", how_much_a_picture_shows),
    Scenario("LOOK-103", "dark places and a player's eyes", "small", dark_places_and_eyes),
    Scenario("LOOK-104", "map judged and set down", "small", map_judged_and_set_down),
    Scenario("LOOK-601", "panel of a plugin", "small", panel_of_a_plugin),
    Scenario("LOOK-105", "animation as poses", "small", animation_as_poses),
    Scenario("LOOK-106", "screen of a player", "small", screen_of_a_player),
    Scenario("LOOK-107", "whole screen of a device", "small", whole_screen_of_a_device, exclusive=True),
    Scenario("LOOK-108", "levels that stay", "small", levels_that_stay, exclusive=True),
    Scenario("LOOK-109", "screen beside its design", "small", screen_beside_its_design),
    Scenario("LOOK-110", "a screen that comes to rest", "small", a_screen_that_comes_to_rest, exclusive=True),
    Scenario("LOOK-111", "faults of a character", "small", faults_of_a_character),
    Scenario("TOOL-009", "saves of a test are a copy", "small", saves_of_a_test_are_a_copy),
    Scenario("TOOL-010", "variants measured in turns", "small", variants_measured_in_turns),
    Scenario("TOOL-011", "way planned in Edit", "small", way_planned_in_edit),
    Scenario("TOOL-012", "world built into Studio", "small", world_built_into_studio),
]
