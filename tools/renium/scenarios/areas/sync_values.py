"""Push and pull of what only a real Studio can show (matrix section O of scenarios/matrix/sync.md, rows
SYNC-301 upward): values Studio saves under other names, whole worlds both ways, terrain, joined parts, and
pushes that are cut off."""

from __future__ import annotations

import difflib
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

from run import RBX, Context, Scenario, ScenarioSkip

MAIN = "src/ServerScriptService/Main.server.luau"
UTIL = "src/ReplicatedStorage/Shared/Util.luau"
WORKSPACE = "instances/Workspace.renium"


def _offline(ctx: Context):
    ctx.open_studio()
    ctx.rbx("lof", ok=None, timeout=60)


def _pull(ctx: Context):
    return ctx.rbx("pl", timeout=180)


def _log() -> str:
    log = Path.home() / ".renium" / "logs" / "daemon.log"
    return log.read_text(encoding="utf-8", errors="replace") if log.exists() else ""


def _push(ctx: Context, *args: str):
    pushed = ctx.rbx("ps", *args, "--yes", ok=None, timeout=240)
    if not pushed.ok:
        told = _log()[-60000:]
        told = "\n".join(line[:400] for line in told.splitlines() if " [renium] " in line and "native capture" not in line)[-4000:]
        ctx.expect(False, f"ps {' '.join(args)}: {pushed.error}; {str(pushed.json)[:3000]}; Renium's log ends with: {told}")
    return pushed


def _stored(ctx: Context, service: str, target: str, name: str):
    return ctx.rbx("bg", service, target, name, timeout=60).json


def _files(ctx: Context) -> dict:
    """What the project holds of the game, by file."""
    held = {}
    for folder in ("src", "instances"):
        for path in sorted((ctx.root / folder).rglob("*")):
            if path.is_file():
                held[path.relative_to(ctx.root).as_posix()] = path.read_bytes()
    return held


def _store_changes(ctx: Context, name: str, before: bytes) -> str:
    older = ctx.root / "Older.renium"
    older.write_bytes(before)
    try:
        told = ctx.rbx("cmp", str(older), str(ctx.root / name), json_mode=False, ok=None, timeout=60).stdout[:1200]
        texts = [ctx.rbx("vct", str(path), json_mode=False, timeout=60).stdout.splitlines() for path in (older, ctx.root / name)]
        return told + "\n".join(list(difflib.unified_diff(*texts, n=0, lineterm=""))[:24])
    finally:
        older.unlink()


def _alike(ctx: Context, what: str):
    """Neither side has anything for the other. Studio's own ids of new instances and what it cooks of a value
    may be new in the files."""
    before = _files(ctx)
    _pull(ctx)
    after = _files(ctx)
    changed = sorted(name for name in before.keys() | after.keys() if before.get(name) != after.get(name))
    told = [_store_changes(ctx, name, before[name]) if name.endswith(".renium") and name in before and name in after else name for name in changed]
    told = [text for text in told if "hold the same" not in text]
    ctx.expect(not told, f"{what}: a pull after it still changed {changed}: {told}")
    again = _push(ctx)
    ctx.expect(again.get("unchanged") is True, f"{what}: a push after it still sent something: {str(again.json)[:600]}")
    compared = ctx.rbx("cmp", "studio", timeout=180)
    ctx.expect(not compared.get("differences"), f"{what}: cmp studio: {str(compared.json)[:600]}")


def files_that_are_there_go(ctx: Context):
    """SYNC-301: ps with several files sends those that are there and names the one that is nowhere; with none
    that is there it sends nothing."""
    _offline(ctx)
    _pull(ctx)
    ctx.write(MAIN, 'print("301")\n')
    ctx.write(UTIL, "return 301\n")
    gone = "src/ServerScriptService/Nowhere.server.luau"
    pushed = _push(ctx, MAIN, gone, UTIL)
    ctx.expect(pushed.get("notFound") == [gone], f"notFound: {pushed.json}")
    ctx.expect("301" in ctx.luau("return game.ServerScriptService.Main.Source"), "the first file is in Studio")
    ctx.expect("301" in ctx.luau("return game.ReplicatedStorage.Shared.Util.Source"), "the last file is in Studio")
    refused = ctx.rbx("ps", gone, "--yes", ok=False, timeout=60)
    ctx.expect_in("Nowhere", refused.error, "a push of nothing but a missing file")
    empty = ctx.rbx("ps", WORKSPACE, "-i", "", "--yes", ok=False, timeout=60)
    ctx.expect(not empty.ok, "an empty id is no whole store")


VALUES = """
local folder = Instance.new("Folder") folder.Name = "Values"
local function make(class, name, props, parent)
    local made = Instance.new(class) made.Name = name
    for key, value in props do made[key] = value end
    made.Parent = parent or folder
    return made
end
local rig = make("Model", "Rig", {})
make("Humanoid", "Humanoid", { MaxHealth = 250, Health = 125 }, rig)
make("IntConstrainedValue", "Whole", { MaxValue = 10, Value = 3 })
make("DoubleConstrainedValue", "Half", { MaxValue = 10, Value = 2.5 })
make("TrussPart", "Truss", { Anchored = true, Size = Vector3.new(2, 8, 2), Position = Vector3.new(0, 40, 0), Style = Enum.Style.BridgeStyleSupports })
local block = make("Part", "Block", { Anchored = true, Position = Vector3.new(0, 60, 0) })
make("BodyVelocity", "Push", { Velocity = Vector3.new(1, 2, 3) }, block)
make("BallSocketConstraint", "Ball", { MaxFrictionTorque = 7 }, block)
make("Attachment", "Arm", { Axis = Vector3.new(0, 1, 0), SecondaryAxis = Vector3.new(1, 0, 0) }, block)
make("DragDetector", "Drag", { Axis = Vector3.new(1, 0, 0) }, block)
make("Decal", "Face", { Texture = "rbxassetid://1" }, block)
folder.Parent = workspace
return true
"""
READ_VALUES = """
local v = workspace.Values
local function r(n) return math.round(n * 1000) / 1000 end
local function three(a) return { r(a.X), r(a.Y), r(a.Z) } end
return { v.Rig.Humanoid.Health, v.Whole.Value, v.Half.Value, v.Truss.Style.Name, three(v.Block.Push.Velocity), v.Block.Ball.MaxFrictionTorque,
    three(v.Block.Arm.Axis), three(v.Block.Drag.Axis), v.Block.Face.Texture }
"""
TURN_VALUES = """
local v = workspace.Values
v.Rig.Humanoid.Health = 60 v.Whole.Value = 8 v.Half.Value = 7.5 v.Truss.Style = Enum.Style.NoSupports
v.Block.Push.Velocity = Vector3.new(4, 5, 6) v.Block.Ball.MaxFrictionTorque = 9
v.Block.Arm.Axis = Vector3.new(0, 0, 1) v.Block.Drag.Axis = Vector3.new(0, 0, 1) v.Block.Face.Texture = "rbxassetid://2"
return true
"""


def values_saved_under_other_names(ctx: Context):
    """SYNC-302: values that Studio saves under another name or as a turn (Health, constrained values, Style,
    a BodyVelocity's Velocity, axes, a Decal's image) come with a pull, go with a push, and then count as equal."""
    _offline(ctx)
    ctx.luau(VALUES)
    _pull(ctx)
    first = ctx.luau(READ_VALUES)
    _alike(ctx, "new values of Studio")
    kept = _files(ctx)
    ctx.luau(TURN_VALUES)
    second = ctx.luau(READ_VALUES)
    ctx.expect(all(a != b for a, b in zip(first, second)), f"each value has another one now: {first} {second}")
    _pull(ctx)
    _alike(ctx, "values changed in Studio")
    for name, data in kept.items():
        (ctx.root / name).write_bytes(data)
    _push(ctx)
    ctx.expect(ctx.luau(READ_VALUES) == first, f"the files' values are in Studio: {ctx.luau(READ_VALUES)}, not {first}")
    _alike(ctx, "values given back by the files")
    for name, change, held in (("Velocity", "workspace.Values.Block.Push.Velocity = Vector3.new(7, 8, 9)", "7"), ("Texture", "workspace.Values.Block.Face.Texture = 'rbxassetid://302'", "302")):
        before = _files(ctx)
        ctx.luau(change + " return true")
        _pull(ctx)
        ctx.expect(_files(ctx) != before, f"{name} changed alone in Studio comes with a pull")
        target = "Values.Block.Push" if name == "Velocity" else "Values.Block.Face"
        ctx.expect_in(held, str(_stored(ctx, "Workspace", target, name)), f"{name} in the files")


def an_image_is_cleared(ctx: Context):
    """SYNC-303: an empty image in the files takes the place of the one Studio has, on a Decal and a Texture."""
    _offline(ctx)
    ctx.luau("for _, class in { 'Decal', 'Texture' } do local face = Instance.new(class) face.Texture = 'rbxassetid://12' face.Parent = workspace.Props.Crate end return true")
    _pull(ctx)
    for class_name in ("Decal", "Texture"):
        ctx.rbx("bs", "Workspace", f"Props.Crate.{class_name}", "-p", "Texture", "--str", "", timeout=60)
    _push(ctx, WORKSPACE)
    left = ctx.luau("local t = {} for _, d in workspace.Props:GetDescendants() do if d:IsA('Decal') then t[#t + 1] = d.Texture end end return t")
    ctx.expect(left == ["", ""], f"both images are gone: {left}")
    _alike(ctx, "a cleared image")


def what_studio_never_saves(ctx: Context):
    """SYNC-304: instances of the engine that Studio never saves stay out of the files and hold up neither a pull
    nor a push."""
    _offline(ctx)
    made = ctx.luau("""local made = {}
        for _, class in { "DataStoreOptions", "DataStoreSetOptions", "AudioSearchParams", "WorkspaceAnnotation", "GetTextBoundsParams" } do
            pcall(function() local item = Instance.new(class) item.Name = "Engine" .. class item.Parent = workspace.Props table.insert(made, class) end)
        end
        workspace.Props.Sign.Value = "304" return made""")
    ctx.expect(len(made) > 0, "Studio made at least one of them")
    _pull(ctx)
    ctx.expect(_stored(ctx, "Workspace", "Props.Sign", "Value") == "304", "the value beside them is in the files")
    ctx.expect("Engine" not in ctx.rbx("tr", "Workspace", "--depth", "4", json_mode=False, timeout=60).stdout, "none of them is in the files")
    ctx.rbx("bs", "Workspace", "Props.Sign", "-p", "Value", "--str", "304b", timeout=60)
    _push(ctx, WORKSPACE)
    ctx.expect(ctx.luau("return workspace.Props.Sign.Value") == "304b", "a push beside them arrives")


def below_an_empty_name(ctx: Context):
    """SYNC-305: what stands below an instance without a name is pulled, edited and pushed like the rest."""
    _offline(ctx)
    ctx.luau("""local bare = Instance.new("Folder") bare.Name = ""
        local inner = Instance.new("Folder") inner.Name = "Inner" inner.Parent = bare
        local sign = Instance.new("StringValue") sign.Name = "Below" sign.Value = "first" sign.Parent = inner
        bare.Parent = workspace.Props return true""")
    _pull(ctx)
    found = ctx.rbx("f", "Workspace", "-n", "Below", "--all", timeout=60).json
    found = found if isinstance(found, list) else found.get("matches", [])
    ctx.expect(len(found) == 1, f"it is in the files once: {found}")
    ctx.rbx("bs", "Workspace", "-i", str(found[0].get("i") or found[0].get("id")), "-p", "Value", "--str", "second", timeout=60)
    _push(ctx, WORKSPACE)
    told = ctx.luau("for _, d in workspace.Props:GetDescendants() do if d.Name == 'Below' then return d.Value end end")
    ctx.expect(told == "second", f"the edit is in Studio: {told}")
    _alike(ctx, "an edit below an empty name")


def another_class_in_place(ctx: Context):
    """SYNC-306: a part that the files give another class changes in its place among its namesakes: its children,
    what refers to it and a model's primary part stay, as does what Studio alone has beside it."""
    _offline(ctx)
    ctx.luau("""local model = Instance.new("Model") model.Name = "Car"
        for at = 1, 3 do local part = Instance.new("Part") part.Name = "Seat" part.Anchored = true part.Position = Vector3.new(at * 8, 30, 0) part.Parent = model
            local mark = Instance.new("IntValue") mark.Name = "Mark" mark.Value = at mark.Parent = part end
        model.PrimaryPart = model:GetChildren()[2]
        local link = Instance.new("ObjectValue") link.Name = "Link" link.Value = model.PrimaryPart link.Parent = workspace.Props
        model.Parent = workspace return true""")
    _pull(ctx)
    ctx.luau('Instance.new("Folder", workspace.Car).Name = "Only" return true')
    ctx.rbx("bs", "Workspace", "Workspace.Car.Seat[2]", "-p", "ClassName", "--str", "WedgePart", timeout=60)
    _push(ctx, WORKSPACE)
    told = ctx.luau("""local car, seats = workspace.Car, {}
        for _, child in car:GetChildren() do if child.Name == "Seat" then seats[child.Mark.Value] = child.ClassName end end
        return { seats[1], seats[2], seats[3], car.PrimaryPart and car.PrimaryPart.Mark.Value, workspace.Props.Link.Value == car.PrimaryPart, car:FindFirstChild("Only") ~= nil }""")
    ctx.expect(told == ["Part", "WedgePart", "Part", 2, True, True], f"classes, primary part, reference and Studio's own: {told}")


def clock_beside_an_import(ctx: Context):
    """SYNC-307: a new time of day goes in one push with new instances below Lighting, whichever of its two names
    the files use."""
    _offline(ctx)
    _pull(ctx)
    for name, value, clock in (("ClockTime", "3.5", 3.5), ("TimeOfDay", "19:15:00", 19.25)):
        ctx.rbx("bs", "Lighting", "-p", name, *(("--num", value) if name == "ClockTime" else ("--str", value)), timeout=60)
        for class_name in ("BloomEffect", "BlurEffect", "Atmosphere"):
            ctx.rbx("ba", "Lighting", "-n", f"{class_name}{name}", "-c", class_name, "--no-parent", timeout=60)
        _push(ctx, "instances/Lighting.renium")
        told = ctx.luau(f"return {{ math.round(game.Lighting.ClockTime * 100) / 100, game.Lighting:FindFirstChild('Atmosphere{name}') ~= nil }}")
        ctx.expect(told == [clock, True], f"{name}: {told}")
    _alike(ctx, "a time of day beside new instances")


WORLD = """
local function make(class, name, props, parent)
    local made = Instance.new(class) made.Name = name
    for key, value in props do made[key] = value end
    made.Parent = parent
    return made
end
local map = make("Folder", "Map", {}, workspace)
local car = make("Model", "Car", {}, map)
local a = make("Part", "Body", { Anchored = true, Position = Vector3.new(0, 20, 0), Color = Color3.fromRGB(12, 200, 99) }, car)
local b = make("Part", "Wheel", { Position = Vector3.new(4, 20, 0) }, car)
make("WeldConstraint", "Hold", { Part0 = a, Part1 = b }, a)
make("Weld", "Old", { Part0 = a, Part1 = make("Part", "Lamp", { Position = Vector3.new(0, 24, 0) }, car), C0 = CFrame.new(0, 4, 0) }, a)
car.PrimaryPart = a
make("SurfaceAppearance", "Skin", {}, make("MeshPart", "Shell", { Anchored = true }, map))
make("Decal", "Face", { Texture = "rbxassetid://12" }, a)
local person = make("Model", "Person", {}, map)
make("Humanoid", "Humanoid", { MaxHealth = 250, Health = 125 }, person)
make("Shirt", "Shirt", { ShirtTemplate = "rbxassetid://12" }, person)
make("Pants", "Pants", { PantsTemplate = "rbxassetid://13" }, person)
make("ParticleEmitter", "Smoke", { Color = ColorSequence.new(Color3.new(1, 0, 0), Color3.new(0, 0, 1)), Size = NumberSequence.new(1, 3) }, a)
local stored = make("Model", "Stored", {}, game.ServerStorage)
local c, d = make("Part", "One", { Position = Vector3.new(0, 0, 0) }, stored), make("Part", "Two", { Position = Vector3.new(0, 3, 0) }, stored)
make("WeldConstraint", "Hold", { Part0 = c, Part1 = d }, c)
local gui = make("ScreenGui", "Shop", {}, game.StarterGui)
make("TextLabel", "Title", { Text = "Shop", FontFace = Font.fromEnum(Enum.Font.GothamBold), Size = UDim2.fromScale(0.5, 0.1) }, gui)
make("ObjectValue", "Target", { Value = car }, game.ReplicatedStorage)
make("Tool", "Sword", { Grip = CFrame.Angles(0, 1, 0) }, game.StarterPack)
game.Lighting.ClockTime = 6.5
game.Lighting.Ambient = Color3.fromRGB(20, 30, 40)
workspace.Gravity = 77
workspace.Terrain:FillBlock(CFrame.new(0, -20, 0), Vector3.new(64, 16, 64), Enum.Material.Grass)
workspace.Terrain:SetMaterialColor(Enum.Material.Grass, Color3.fromRGB(1, 222, 3))
local physics = game:GetService("PhysicsService")
if not physics:IsCollisionGroupRegistered("Cars") then physics:RegisterCollisionGroup("Cars") end
physics:CollisionGroupSetCollidable("Cars", "Default", false)
b.CollisionGroup = "Cars"
return true
"""
READ_WORLD = """
local function r(n) return math.round(n * 1000) / 1000 end
local function three(a) return { r(a.X), r(a.Y), r(a.Z) } end
local function colors(c) return { r(c.R * 255), r(c.G * 255), r(c.B * 255) } end
local map, physics = workspace.Map, game:GetService("PhysicsService")
local car, person, stored = map.Car, map.Person, game.ServerStorage.Stored
return { three(car.Body.Position), three(car.Wheel.Position), three(car.Lamp.Position), car.PrimaryPart == car.Body, car.Body.Hold.Part1 == car.Wheel,
    three(car.Body.Old.C0.Position), car.Body.Face.Texture, person.Humanoid.Health, person.Shirt.ShirtTemplate, person.Pants.PantsTemplate,
    r(car.Body.Smoke.Size.Keypoints[2].Value), three(stored.Two.Position - stored.One.Position), game.StarterGui.Shop.Title.FontFace.Family,
    game.ReplicatedStorage.Target.Value == car, r(game.Lighting.ClockTime), colors(game.Lighting.Ambient), workspace.Gravity,
    workspace.Terrain:CountCells(), colors(workspace.Terrain:GetMaterialColor(Enum.Material.Grass)), car.Wheel.CollisionGroup,
    physics:CollisionGroupsAreCollidable("Cars", "Default"), three(game.StarterPack.Sword.Grip.LookVector) }
"""
CLEAR_WORLD = """
workspace.Map:Destroy() game.ServerStorage.Stored:Destroy() game.StarterGui.Shop:Destroy() game.ReplicatedStorage.Target:Destroy() game.StarterPack.Sword:Destroy()
game.Lighting.ClockTime = 14 game.Lighting.Ambient = Color3.new() workspace.Gravity = 196.2 workspace.Terrain:Clear()
return workspace.Terrain:CountCells()
"""


def a_world_into_an_empty_place(ctx: Context):
    """SYNC-308: a world of every kind of thing (joints, clothes, terrain, groups, lighting, a UI) goes from the
    files into a place without it in one push, arrives as it was, and the files stay as a pull had written them."""
    _offline(ctx)
    ctx.luau(WORLD)
    _pull(ctx)
    made, held = ctx.luau(READ_WORLD), _files(ctx)
    ctx.expect(ctx.luau(CLEAR_WORLD) == 0, "Studio is empty again")
    pushed = _push(ctx, "--replace-studio")
    ctx.expect(pushed.get("verified") is not False, f"the push is verified: {str(pushed.json)[:600]}")
    there = ctx.luau(READ_WORLD)
    ctx.expect(there == made, f"Studio has what it had: {[pair for pair in zip(made, there) if pair[0] != pair[1]]}")
    _alike(ctx, "a whole world")
    told = [_store_changes(ctx, name, held[name]) if name in held and name.endswith(".renium") else name for name, data in _files(ctx).items() if held.get(name) != data]
    told = [text for text in told if "hold the same" not in text]
    ctx.expect(not told and held.keys() == _files(ctx).keys(), f"the files hold what the pull had them hold: {told}")


def terrain_both_ways(ctx: Context):
    """SYNC-309: terrain painted, dug and cleared on one side is the same on the other, also cleared to nothing by
    the files, and more of it than one message holds."""
    _offline(ctx)
    cells = "return workspace.Terrain:CountCells()"
    _pull(ctx)
    bare = (ctx.root / WORKSPACE).read_bytes()
    ctx.luau("workspace.Terrain:FillBlock(CFrame.new(0, -40, 0), Vector3.new(128, 32, 128), Enum.Material.Rock) return true")
    _pull(ctx)
    full, filled = (ctx.root / WORKSPACE).read_bytes(), ctx.luau(cells)
    ctx.luau("workspace.Terrain:FillBall(Vector3.new(0, -24, 0), 20, Enum.Material.Air) return true")
    _pull(ctx)
    ctx.expect((ctx.root / WORKSPACE).read_bytes() != full and ctx.luau(cells) < filled, "the hole is in the files")
    (ctx.root / WORKSPACE).write_bytes(full)
    _push(ctx, WORKSPACE)
    ctx.expect(ctx.luau(cells) == filled, f"the files' terrain is back: {ctx.luau(cells)}, not {filled}")
    (ctx.root / WORKSPACE).write_bytes(bare)
    _push(ctx, WORKSPACE)
    ctx.expect(ctx.luau(cells) == 0, "the files cleared it")
    _alike(ctx, "cleared terrain")
    ctx.luau("""local rng, size = Random.new(309), 64
        local kinds = { Enum.Material.Rock, Enum.Material.Grass, Enum.Material.Sand, Enum.Material.Mud, Enum.Material.Snow, Enum.Material.Slate }
        for x = 0, 3 do for z = 0, 3 do
            local materials, filled = {}, {}
            for i = 1, size do materials[i], filled[i] = {}, {} for j = 1, size do
                local m, o = table.create(size), table.create(size)
                for k = 1, size do m[k] = kinds[rng:NextInteger(1, #kinds)] o[k] = rng:NextInteger(40, 256) / 256 end
                materials[i][j], filled[i][j] = m, o end end
            local at = Vector3.new(x, 0, z) * size * 4
            workspace.Terrain:WriteVoxels(Region3.new(at, at + Vector3.one * size * 4), 4, materials, filled) task.wait()
        end end return true""", timeout=240)
    _pull(ctx)
    held, many = (ctx.root / WORKSPACE).read_bytes(), ctx.luau(cells)
    ctx.luau("workspace.Terrain:Clear() return true")
    ctx.expect(many > 2_000_000, f"enough of it: {many} cells")
    _pull(ctx)
    (ctx.root / WORKSPACE).write_bytes(held)
    _push(ctx, WORKSPACE)
    ctx.expect(ctx.luau(cells) == many, f"all of it arrived: {ctx.luau(cells)}, not {many}")


def joined_parts_follow(ctx: Context):
    """SYNC-310: what moves along with a joined part comes with the pull: the parts a weld holds, a weld that was
    only switched off, a part moved with its weld gone in the same moment, and one placed through a Motor6D."""
    _offline(ctx)
    ctx.luau("""local model = Instance.new("Model") model.Name = "Rig"
        local function part(name, x) local made = Instance.new("Part") made.Name = name made.Anchored = name == "Base" made.Position = Vector3.new(x, 50, 0) made.Parent = model return made end
        local function join(class, name, a, b) local made = Instance.new(class) made.Name = name made.Part0 = a made.Part1 = b made.Parent = a return made end
        local base = part("Base", 0)
        join("WeldConstraint", "Hold", base, part("Held", 4)) join("WeldConstraint", "Off", base, part("Loose", 8)) join("WeldConstraint", "Gone", base, part("Free", 12))
        join("Motor6D", "Joint", base, part("Arm", 0)).C0 = CFrame.new(0, 4, 0)
        model.Parent = workspace return true""")
    _pull(ctx)
    ctx.luau("""local rig = workspace.Rig
        rig.Base.CFrame += Vector3.new(0, 10, 0) rig.Base.Off.Enabled = false rig.Base.Gone:Destroy()
        rig.Base.Joint.C0 = CFrame.new(0, 6, 0) return true""")
    _pull(ctx)
    for name in ("Base", "Held", "Loose", "Free", "Arm"):
        studio = ctx.luau(f"local p = workspace.Rig.{name}.Position return {{ p.X, p.Y, p.Z }}")
        text = json.dumps(_stored(ctx, "Workspace", f"Rig.{name}", "CFrame"))
        stored = [float(n) for n in json.loads(text[text.index("["):text.index("]") + 1])[:3]]
        ctx.expect(all(abs(a - b) < 0.01 for a, b in zip(studio, stored)), f"{name} stands at {studio} in Studio, at {stored} in the files")
    ctx.expect(_stored(ctx, "Workspace", "Rig.Base.Off", "Enabled") is False, "the weld that was switched off is off in the files")
    _alike(ctx, "moved joined parts")


def namesakes_from_two_places(ctx: Context):
    """SYNC-311: instances of one name that the files moved out of two folders into a third stand there in the
    files' order, and a later edit of one reaches that one."""
    _offline(ctx)
    ctx.luau("""local folder = Instance.new("Folder") folder.Name = "Sort"
        for name, values in { One = { "a", "b" }, Two = { "c" }, Three = { "d" } } do
            local box = Instance.new("Folder") box.Name = name box.Parent = folder
            for _, value in values do local item = Instance.new("StringValue") item.Name = "Item" item.Value = value item.Parent = box end
        end folder.Parent = workspace return true""")
    _pull(ctx)
    for source in ("Two.Item", "One.Item[2]", "One.Item"):
        ctx.rbx("mv", f"Workspace.Sort.{source}", "Workspace.Sort.Three", timeout=60)
    _push(ctx, WORKSPACE)
    order = "local t = {} for _, item in workspace.Sort.Three:GetChildren() do t[#t + 1] = item.Value end return t"
    studio = ctx.luau(order)
    held = [_stored(ctx, "Workspace", f"Workspace.Sort.Three.Item[{at}]", "Value") for at in range(1, 5)]
    ctx.expect(studio == held and sorted(held) == ["a", "b", "c", "d"], f"Studio has {studio}, the files {held}")
    ctx.rbx("bs", "Workspace", "Workspace.Sort.Three.Item[3]", "-p", "Value", "--str", "changed", timeout=60)
    _push(ctx, WORKSPACE)
    held[2] = "changed"
    ctx.expect(ctx.luau(order) == held, f"the third one alone changed: {ctx.luau(order)}, not {held}")


def _daemon_pid(ctx: Context) -> int:
    told = ctx.rbx("dm", "status", timeout=60).json
    rows = told.get("daemons") or [told]
    return next(int(row["pid"]) for row in rows if row.get("pid"))


def a_push_that_is_cut_off(ctx: Context):
    """SYNC-312: a push that ends with its Renium at any moment leaves all of it or nothing in Studio, and the next
    push works at once and ends with what the files hold."""
    _offline(ctx)
    _pull(ctx)
    count = "return { #workspace:GetDescendants(), #workspace.Many:GetChildren(), workspace.Gravity, game.ServerScriptService.Main.Source }"
    whole, cut = 0.0, 0
    for turn, part in enumerate((1, 1, 0.2, 0.35, 0.5, 0.65, 0.8)):
        batch = [] if turn else [{"op": "add", "parent": "Workspace", "name": "Many", "class": "Folder"}]
        batch += [{"op": "add", "parent": "Workspace.Many", "name": f"Turn{turn}_{at}", "class": "Part", "props": {"Anchored": True, "Position": [at, 90 + turn, 0]}} for at in range(1500)]
        ctx.rbx("ba", "--batch", "-", stdin=json.dumps(batch), timeout=120)
        ctx.rbx("bs", "Workspace", "-p", "Gravity", "--num", str(100 + turn), timeout=60)
        ctx.write(MAIN, f'print("turn {turn}")\n')
        before = ctx.luau(count) if part < 1 else None
        pid, env = _daemon_pid(ctx), dict(os.environ, RENIUM_PLACE=str(ctx.root / ctx.place))
        push = subprocess.Popen([RBX, "--output-mode", "json", "ps", "--yes"], cwd=ctx.root, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if part == 1:
            started = time.monotonic()
            push.wait(timeout=240)
            whole = time.monotonic() - started
            continue
        wait = whole * part
        time.sleep(wait)
        cut += push.poll() is None
        if turn != 3:  # left alone, it starts Renium again and sends the push anew
            push.kill()
        if os.name == "nt":
            subprocess.run(["taskkill", "/F", "/PID", str(pid)], capture_output=True, timeout=30)
        else:
            os.kill(pid, 9)
        push.wait(timeout=120)
        now = ctx.luau(count)
        new = [now[1] == 1500 * (turn + 1), now[2] == 100 + turn, f"turn {turn}" in now[3]]
        ctx.expect(all(new) or now == before, f"cut off at {wait:.2f} of {whole:.2f} s Studio has a part of the push: {now}, {before} before it")
        started = time.monotonic()
        _push(ctx)
        ctx.expect(time.monotonic() - started < 20 + 3 * whole, f"the push after one that was cut off at {wait} s took {time.monotonic() - started:.0f} s")
        told = ctx.luau(count)
        ctx.expect(told[1] == 1500 * (turn + 1) and told[2] == 100 + turn and f"turn {turn}" in told[3], f"cut off at {wait} s: {told}")
    ctx.expect(cut > 2, f"only {cut} of 5 pushes were cut off, with {whole:.2f} s for a whole one")
    _alike(ctx, "pushes that were cut off")


def compared_with_studio(ctx: Context):
    """SYNC-313: cmp studio names the place it compared and what differs there, --scripts-only the scripts alone,
    and two store files are compared by themselves."""
    _offline(ctx)
    _pull(ctx)
    before = ctx.root / "Before.renium"
    before.write_bytes((ctx.root / WORKSPACE).read_bytes())
    try:
        ctx.luau("""workspace.Gravity = 99 local model = Instance.new("Model") model.Name = "New" model.Parent = workspace
            game.ServerScriptService.Main.Source = "print('313')" return true""")
        told = ctx.rbx("cmp", "studio", json_mode=False, timeout=180).stdout
        for word in ("Gravity", "New", "Main"):
            ctx.expect_in(word, told, "cmp studio")
        ctx.expect_in(Path(ctx.place).stem, told, "the place that was compared")
        scripts = ctx.rbx("cmp", "studio", "--scripts-only", json_mode=False, timeout=180).stdout
        ctx.expect("Main" in scripts and "Gravity" not in scripts, f"--scripts-only: {scripts[:400]}")
        _pull(ctx)
        stores = ctx.rbx("cmp", str(before), str(ctx.root / WORKSPACE), json_mode=False, ok=None, timeout=60).stdout
        ctx.expect("Gravity" in stores and "New" in stores, f"two stores: {stores[:400]}")
    finally:
        before.unlink()


def a_union_takes_its_shapes(ctx: Context):
    """SYNC-314: a union takes the collision and the fluid fidelity of the files, which Studio cooks a moment
    later, and gives them back with the undo of the push."""
    _offline(ctx)
    ctx.luau("""local a, b = Instance.new("Part"), Instance.new("Part") a.Size, b.Size, b.Position = Vector3.one * 8, Vector3.one * 8, Vector3.new(4, 4, 4)
        a.Parent = workspace b.Parent = workspace
        local union = a:UnionAsync({ b }) union.Name = "Union" union.Anchored = true union.Parent = workspace a:Destroy() b:Destroy() return union.ClassName""", timeout=120)
    _pull(ctx)
    read = "return { workspace.Union.CollisionFidelity.Name, workspace.Union.FluidFidelity.Name }"
    before = ctx.luau(read)
    for name, item in (("CollisionFidelity", "PreciseConvexDecomposition"), ("FluidFidelity", "UseCollisionGeometry")):
        ctx.rbx("bs", "Workspace", "Union", "-p", name, "--str", item, timeout=60)
    pushed = _push(ctx, WORKSPACE)
    wanted = ["PreciseConvexDecomposition", "UseCollisionGeometry"]
    ctx.expect(ctx.luau(read) == wanted and before != wanted, f"the union has the files' shapes: {ctx.luau(read)}, before {before}: {str(pushed.json)[:400]}")
    _alike(ctx, "the shapes of a union")


def the_files_own_work(ctx: Context):
    """SYNC-315: a pull leaves what was edited, added and deleted in the files as it is and brings what changed in
    Studio beside it; with --replace-local it takes all of Studio, and the undo of that brings the files' work back."""
    _offline(ctx)
    _pull(ctx)
    own = "src/ReplicatedStorage/Shared/Own315.luau"
    ctx.write(MAIN, 'print("315")\n')
    ctx.write(own, "return 315\n")
    (ctx.root / UTIL).unlink()
    ctx.luau("workspace.Gravity = 31.5 return true")
    _pull(ctx)
    ctx.expect("315" in (ctx.root / MAIN).read_text(encoding="utf-8"), "the edited script stays")
    ctx.expect((ctx.root / own).is_file() and not (ctx.root / UTIL).exists(), "the new script stays and the deleted one stays gone")
    ctx.expect(_stored(ctx, "Workspace", "Workspace", "Gravity") == 31.5, "what changed in Studio is in the files")
    mine = _files(ctx)
    ctx.rbx("pl", "--replace-local", timeout=180)
    ctx.expect("315" not in (ctx.root / MAIN).read_text(encoding="utf-8"), "the script is Studio's")
    ctx.expect((ctx.root / UTIL).is_file() and not (ctx.root / own).exists(), "so are the deleted script and the new one")
    _alike(ctx, "all of Studio")
    ctx.rbx("rev", "--sync", "latest", timeout=120)
    back = _files(ctx)
    ctx.expect(all(back.get(name) == mine.get(name) for name in (MAIN, UTIL, own)), "the undo brings the files' work back")


def _conflicts(ctx: Context) -> dict:
    """The conflicts that wait, by what they are about."""
    told, found = ctx.rbx("lst", "--details", ok=None, timeout=120), {}
    left = [told.json]
    while left:
        at = left.pop()
        if isinstance(at, dict) and "id" in at and "kind" in at:
            found[at.get("field") if at.get("field") not in (None, "Source") else at.get("path")] = at["id"]
        elif isinstance(at, (dict, list)):
            left += at.values() if isinstance(at, dict) else at
    return found


def conflicts_decided_one_by_one(ctx: Context):
    """SYNC-316: of several conflicts each goes to the side that --resolve names for its id; nothing moves while one
    is open, and an id decided for both sides or one that is not open is refused."""
    _offline(ctx)
    _pull(ctx)
    ctx.write(MAIN, 'print("files 316")\n')
    ctx.write(UTIL, "return 'files 316'\n")
    ctx.rbx("bs", "Workspace", "-p", "Gravity", "--num", "31", timeout=60)
    ctx.luau("""game.ServerScriptService.Main.Source = "print('studio 316')" game.ReplicatedStorage.Shared.Util.Source = "return 'studio 316'"
        workspace.Gravity = 62 return true""")
    ctx.rbx("lon", ok=False, timeout=200)
    ids = _conflicts(ctx)
    ctx.expect(set(ids) == {MAIN, UTIL, "Gravity"}, f"three conflicts: {ids}")
    studio = """return { game.ServerScriptService.Main.Source, game.ReplicatedStorage.Shared.Util.Source, workspace.Gravity }"""
    held, there = _files(ctx), ctx.luau(studio)
    both = ctx.rbx("lon", "--resolve", f"{ids[MAIN]}=studio", "--resolve", f"{ids[MAIN]}=editor", ok=False, timeout=200)
    ctx.expect_in("both sides", both.error, "one id for both sides")
    ctx.rbx("lon", "--resolve", "0a1b2c3d=studio", ok=False, timeout=200)
    ctx.rbx("lon", "--resolve", f"{ids[MAIN]}=studio", ok=False, timeout=200)
    ctx.expect(_files(ctx) == held and ctx.luau(studio) == there, "nothing moved while one was open")
    ctx.rbx("lon", "--resolve", f"{ids[MAIN]}=studio", f"{ids[UTIL]}=editor", "--resolve", f"{ids['Gravity']}=files", "--wait", "60", timeout=200)
    ctx.rbx("lof", timeout=60)
    main, util, gravity = ctx.luau(studio)
    ctx.expect("studio 316" in main and "studio 316" in ctx.read(MAIN), f"Main is Studio's: {main} {ctx.read(MAIN)}")
    ctx.expect("files 316" in util and "files 316" in ctx.read(UTIL), f"Util is the files': {util} {ctx.read(UTIL)}")
    ctx.expect(gravity == 31 and _stored(ctx, "Workspace", "Workspace", "Gravity") == 31, f"Gravity is the files': {gravity}")
    _alike(ctx, "decided conflicts")


def chosen_values_and_instances(ctx: Context):
    """SYNC-317: ps STORE -t NAME sends that property alone, ps STORE -u what is new or changed and removes nothing,
    and what was left goes with the next push."""
    _offline(ctx)
    ctx.luau("""for at = 1, 3 do local part = Instance.new("Part") part.Name = "Chosen" .. at part.Anchored = true part.Parent = workspace end return true""")
    _pull(ctx)
    ctx.rbx("bs", "Workspace", "Chosen1", "-p", "Transparency", "--num", "0.5", timeout=60)
    ctx.rbx("bs", "Workspace", "Chosen1", "-p", "Reflectance", "--num", "0.25", timeout=60)
    ctx.rbx("rm", "Workspace", "Chosen2", timeout=60)
    ctx.rbx("ba", "Workspace", "-n", "Chosen4", "-c", "Part", "--no-parent", timeout=60)
    studio = """local one = workspace.Chosen1
        return { one.Transparency, one.Reflectance, workspace:FindFirstChild("Chosen2") ~= nil, workspace:FindFirstChild("Chosen4") ~= nil }"""
    _push(ctx, WORKSPACE, "-t", "Transparency")
    ctx.expect(ctx.luau(studio) == [0.5, 0, True, False], f"-t Transparency: {ctx.luau(studio)}")
    _push(ctx, WORKSPACE, "-u")
    ctx.expect(ctx.luau(studio) == [0.5, 0.25, True, True], f"-u: {ctx.luau(studio)}")
    _push(ctx)
    ctx.expect(ctx.luau(studio) == [0.5, 0.25, False, True], f"the next push: {ctx.luau(studio)}")
    _alike(ctx, "chosen values and instances")


def a_script_that_is_no_luau(ctx: Context):
    """SYNC-318: ps of a script file that does not parse sends nothing and names the line; with --no-check the text
    goes as it is."""
    _offline(ctx)
    _pull(ctx)
    source = "return game.ReplicatedStorage.Shared.Util.Source"
    before = ctx.luau(source)
    ctx.write(UTIL, "return 1\nlocal = 318\n")
    refused = ctx.rbx("ps", UTIL, "--yes", ok=False, timeout=60)
    ctx.expect("Util.luau" in refused.error and "syntax error: 2:" in refused.error, f"the line that does not parse: {refused.error}")
    ctx.expect(ctx.luau(source) == before, "Studio keeps its text")
    _push(ctx, UTIL, "--no-check")
    ctx.expect("local = 318" in ctx.luau(source), "the text is in Studio")
    _alike(ctx, "a text that is no Luau")


def a_linked_file_goes_alone(ctx: Context):
    """SYNC-320: after an edit of a file that two read-only copies share, ps sends the copies and reads no more of
    Studio than after any other edit."""
    ctx.write("links/Tool.luau", "return 1\n")
    for path in ("ReplicatedStorage.Shared.Tool", "ServerStorage.Tool"):
        ctx.rbx("lka", "--id", "tool", "--source", "links/Tool.luau", "--path", path, timeout=60)
    ctx.rbx("lk", timeout=60)
    _offline(ctx)
    _push(ctx)
    _pull(ctx)
    ctx.write("links/Tool.luau", "return 320\n")
    ctx.rbx("lk", timeout=60)
    before = len(_log())
    _push(ctx)
    said = _log()[before:]
    read = [int(count) for count in re.findall(r"export start: .*services=(\d+)", said)]
    why = re.findall(r".*(?:cache miss|baseline).*", said)
    ctx.expect(all(count < 4 for count in read), f"services read by the push: {read}, {why}")
    told = ctx.luau("return { game.ReplicatedStorage.Shared.Tool.Source, game.ServerStorage.Tool.Source }")
    ctx.expect(all("320" in text for text in told), f"both copies are in Studio: {told}")
    _alike(ctx, "an edit of a linked file")


def what_filters_keep_out_of_a_push(ctx: Context):
    """SYNC-321: what `filters` of the project leave out on the way to Studio stays there as it is: an instance with
    its edits and removal in the files, and one property of all others."""
    _offline(ctx)
    ctx.luau("""for _, name in { "Guarded", "Open", "Other" } do local part = Instance.new("Part") part.Name = name part.Anchored = true part.Parent = workspace.Props end return true""")
    _pull(ctx)
    ctx.write("renium.project.jsonc", """{ "schemaVersion": 1, "filters": [
        { "action": "ignore", "direction": "files-to-studio", "name": "Guarded" },
        { "action": "ignore", "direction": "files-to-studio", "property": "Transparency" } ] }""")
    for name in ("Guarded", "Open"):
        for value, number in (("Transparency", "0.5"), ("Reflectance", "0.25")):
            ctx.rbx("bs", "Workspace", f"Props.{name}", "-p", value, "--num", number, timeout=60)
    studio = """local t = {} for _, name in { "Guarded", "Open", "Other" } do local part = workspace.Props:FindFirstChild(name)
        t[#t + 1] = part and { part.Transparency, part.Reflectance } or false end return t"""
    _push(ctx)
    told = ctx.luau(studio)
    ctx.expect(told == [[0, 0], [0, 0.25], [0, 0]], f"only the other value of the other part went: {told}")
    _pull(ctx)
    held = [_stored(ctx, "Workspace", f"Props.{name}", value) for name, value in (("Guarded", "Transparency"), ("Guarded", "Reflectance"), ("Open", "Transparency"))]
    ctx.expect(held == [0.5, 0.25, 0.5], f"a pull leaves the files what did not go: {held}")
    for name in ("Guarded", "Other"):
        ctx.rbx("rm", "Workspace", f"Props.{name}", timeout=60)
    _push(ctx)
    told = ctx.luau(studio)
    ctx.expect(told == [[0, 0], [0, 0.25], False], f"only the other part is removed: {told}")
    _pull(ctx)
    gone = ctx.rbx("bg", "Workspace", "Props.Guarded", "Reflectance", ok=None, timeout=60)
    ctx.expect(not gone.ok, f"a pull brings nothing back that the files removed: {gone.json}")


def a_whole_service_beside_filters(ctx: Context):
    """SYNC-526: `ps -s SERVICE --replace-studio` in a project with `filters` makes a service what the files hold, a
    small one and one of more than 5,000 instances: what only Studio has goes, what the filters name stays with
    what it stands in, and what both have is the same instance as before."""
    _offline(ctx)
    services = {"ReplicatedStorage": 3, "ServerStorage": 5200}
    for service, count in services.items():
        ctx.luau(f"""local many = Instance.new("Folder") many.Name = "Many"
            for i = 1, {count} do local value = Instance.new("IntValue") value.Name = "V" .. i value.Value = i value.Parent = many end
            local turned = Instance.new("Folder") turned.Name = "Turned" turned.Parent = many
            many.Parent = game:GetService("{service}") return true""", timeout=120)
    _pull(ctx)
    ctx.write("renium.project.jsonc", """{ "schemaVersion": 1, "filters": [
        { "action": "ignore", "direction": "files-to-studio", "name": "Guarded" },
        { "action": "ignore", "direction": "files-to-studio", "glob": "**/Guarded/**" } ] }""")
    shown = """local many = game:GetService("SERVICE").Many local function child(name) return many:FindFirstChild(name) end
        local function below(name) local t = {} for _, inner in child(name) and child(name):GetDescendants() or {} do table.insert(t, inner.Name) end return table.concat(t, " ") end
        return { #many:GetChildren(), child("V1").Value, child("Fresh") and child("Fresh").Value or false, child("Turned").ClassName,
            child("Stray") ~= nil, below("Guarded"), below("Holder") }"""
    same = """local many = game:GetService("SERVICE").Many return { many:GetDebugId(), many.V1:GetDebugId(), many.V3:GetDebugId() }"""
    for service, count in services.items():
        ctx.rbx("bs", service, "Many.V1", "-p", "Value", "--num", "-7", timeout=60)
        ctx.rbx("ba", service, "Many", "-n", "Fresh", "-c", "IntValue", "-p", "Value=9", timeout=60)
        ctx.rbx("rm", service, "Many.Turned", timeout=60)
        ctx.rbx("ba", service, "Many", "-n", "Turned", "-c", "Configuration", timeout=60)
        ctx.luau(f"""local many = game:GetService("{service}").Many for _, name in {{ "Stray", "Guarded" }} do
            local folder = Instance.new("Folder") folder.Name = name Instance.new("IntValue", folder).Name = "Inner" folder.Parent = many end
            local holder = many.Stray:Clone() holder.Name = "Holder" many.Guarded:Clone().Parent = holder holder.Parent = many return true""")
        before = ctx.luau(same.replace("SERVICE", service))
        _push(ctx, "-s", service, "--replace-studio")
        told = ctx.luau(shown.replace("SERVICE", service))
        ctx.expect(told == [count + 4, -7, 9, "Configuration", False, "Inner", "Guarded Inner"], f"{service} after the push: {told}")
        ctx.expect(ctx.luau(same.replace("SERVICE", service)) == before, f"{service}: what both have was made anew")


def a_model_that_gets_another_scale(ctx: Context):
    """SYNC-527: files from before a model was scaled scale it back in Studio, by a push and with Live Sync on:
    its parts have the sizes of the files, and nothing of it counts as an edit of somebody in Studio."""
    _offline(ctx)
    ctx.luau("""local model = Instance.new("Model") model.Name = "Tower" for i = 1, 3 do local part = Instance.new("Part") part.Name = "P" .. i part.Anchored = true part.Size = Vector3.new(2, 2, 2)
        part.Position = Vector3.new(0, 500 + 2 * i, 0) part.Parent = model end model.PrimaryPart = model.P1 model.Parent = workspace return true""", timeout=60)
    _pull(ctx)
    store = ctx.root / WORKSPACE
    before = store.read_bytes()
    for live in (False, True):
        ctx.luau("workspace.Tower:ScaleTo(2) return true")
        _pull(ctx)
        ctx.expect(store.read_bytes() != before, "the files of the larger one")
        if live:
            ctx.rbx("lon", timeout=120)
        store.write_bytes(before)
        if not live:
            _push(ctx)
        told = None
        for _ in range(60):
            told = ctx.luau("local m = workspace.Tower return { m:GetScale(), m.P3.Size.X, math.round(m.P3.Position.Y - m.P1.Position.Y) }")
            if told == [1, 2, 4]:
                break
            time.sleep(0.25)
        ctx.expect(told == [1, 2, 4], f"scaled back (live {live}): {told}")
        time.sleep(1)
        ctx.expect(not ctx.rbx("st", timeout=60).get("pendingChanges") and store.read_bytes() == before, f"what Studio did with the scale is no edit there (live {live})")
    ctx.rbx("lof", ok=None, timeout=60)


def a_folder_without_its_record(ctx: Context):
    """SYNC-528: a project folder without its `.renium`, as `git clone` gives it, knows after a push what both sides
    hold, also in the services where that push changed nothing: the next edit of a file there goes to Studio, and to
    an instance that was renamed there since."""
    _offline(ctx)
    store = ctx.root / WORKSPACE
    older = store.read_bytes()
    _push(ctx)
    _pull(ctx)
    store.write_bytes(older)
    shutil.rmtree(ctx.root / ".renium")
    _push(ctx, "--replace-studio")
    _pull(ctx)
    ctx.luau("workspace.Props.Sign.Name = 'Board' return true")
    ctx.rbx("bs", "Workspace", "Props.Sign", "-p", "Value", "--str", "528", "--push", timeout=60)
    there = ctx.luau("local props = workspace.Props return { props:FindFirstChild('Sign') == nil, props:FindFirstChild('Board') and props.Board.Value }")
    ctx.expect(there == [True, "528"], f"the edit of one that Studio renamed since: {there}")
    for gravity, (kind, restarted) in enumerate((("first", False), ("second", False), ("first", True), ("second", True)), 120):
        ctx.luau(f"game:GetService('Lighting').Brightness = {gravity / 100} return true")
        if restarted:
            ctx.rbx("dm", "stop", os.environ.get("RENIUM_DAEMON_NAME", "default"), ok=None, timeout=60)
            time.sleep(1)
        shutil.rmtree(ctx.root / ".renium")
        for _ in range(1 if kind == "first" else 2):
            _push(ctx, "--replace-studio")
        ctx.rbx("bs", "Workspace", "-p", "Gravity", "--num", str(gravity), timeout=60)
        pushed = ctx.rbx("ps", WORKSPACE, "--yes", ok=None, timeout=120)
        ctx.expect(pushed.ok and ctx.luau("return workspace.Gravity") == gravity, f"an edit after the {kind} push (Renium started again: {restarted}): {pushed.error}")


def filters_under_live_sync(ctx: Context):
    """SYNC-323: under Live Sync too, what `filters` keep from Studio stays there as it is and the files keep their
    work, while all else goes on."""
    _offline(ctx)
    ctx.luau("""for _, name in { "Guarded", "Open" } do local part = Instance.new("Part") part.Name = name part.Anchored = true part.Parent = workspace.Props end return true""")
    _pull(ctx)
    ctx.write("renium.project.jsonc", """{ "schemaVersion": 1, "filters": [
        { "action": "ignore", "direction": "files-to-studio", "name": "Guarded" },
        { "action": "ignore", "direction": "files-to-studio", "class": "ModuleScript" } ] }""")
    util, main = ctx.read(UTIL), ctx.read(MAIN)
    ctx.rbx("lon", "--wait", "60", timeout=200)
    studio = """local part = workspace.Props:FindFirstChild("Open") return { workspace.Props:FindFirstChild("Guarded") ~= nil, part and part.Reflectance,
        game.ServerScriptService.Main.Source, game.ReplicatedStorage.Shared.Util.Source, game.ReplicatedStorage.Shared:FindFirstChild("Fresh") ~= nil }"""

    def reaches(reflectance: float, text: str, what: str):
        end = time.monotonic() + 30
        while (told := ctx.luau(studio))[1:3] != [reflectance, text] and time.monotonic() < end:
            time.sleep(0.5)
        ctx.expect(told == [True, reflectance, text, util, False], f"{what}: {told}; {ctx.rbx('lst', ok=None, timeout=60).json}")

    ctx.write(UTIL, util + "-- of the files\n")
    ctx.write("src/ReplicatedStorage/Shared/Fresh.luau", "return 323\n")
    ctx.rbx("rm", "Workspace", "Props.Guarded", timeout=60)
    ctx.rbx("bs", "Workspace", "Props.Open", "-p", "Reflectance", "--num", "0.25", timeout=60)
    ctx.write(MAIN, 'print("one")\n')
    reaches(0.25, 'print("one")\n', "the first edits")
    ctx.luau("workspace.Gravity = 77 return true")
    ctx.write(MAIN, 'print("two")\n')
    ctx.rbx("bs", "Workspace", "Props.Open", "-p", "Reflectance", "--num", "0.5", timeout=60)
    reaches(0.5, 'print("two")\n', "edits after them")
    end = time.monotonic() + 30
    while _stored(ctx, "Workspace", "", "Gravity") != 77 and time.monotonic() < end:
        time.sleep(0.5)

    def kept(when: str):
        ctx.expect(_stored(ctx, "Workspace", "", "Gravity") == 77, f"{when} Studio's own change is in the files")
        gone = ctx.rbx("bg", "Workspace", "Props.Guarded", "Reflectance", ok=None, timeout=60)
        ctx.expect(not gone.ok, f"{when} the part stays out of the files: {gone.json}")
        ctx.expect("of the files" in ctx.read(UTIL) and "323" in ctx.read("src/ReplicatedStorage/Shared/Fresh.luau"), f"{when} the files keep their texts")

    kept("under Live Sync")
    ctx.rbx("lof", timeout=60)
    _pull(ctx)
    kept("after a pull")
    ctx.rbx("lon", "--wait", "60", timeout=200)
    reaches(0.5, 'print("two")\n', "Live Sync again")
    kept("under Live Sync again")


def a_clamped_value_under_live_sync(ctx: Context):
    """SYNC-326: Live Sync names a value that Studio clamps, also where it comes with a new instance, and that the instance
    then is renamed and moved changes nothing about it: the files keep their value and no conflict comes of it."""
    _offline(ctx)
    _pull(ctx)
    ctx.rbx("lon", "--wait", "60", timeout=200)
    wrong = []

    def until(told, expected, what: str):
        end = time.monotonic() + 30
        while (found := told()) != expected and time.monotonic() < end:
            time.sleep(0.2)
        if found != expected:
            wrong.append(f"{what}: {found}, not {expected}")

    def stands(service: str, place: str, what: str):
        there = f"local at = game.{service} for _, name in string.split('{place}', '.') do at = at and at:FindFirstChild(name) end return at and at.Volume"
        until(lambda: ctx.luau(there), 10, f"{what}, in Studio")
        note = str(ctx.rbx("lst", "--wait", "60", timeout=120).pointer("/daemon/note"))
        named = re.findall(r"[\w.]+\.Volume", note)
        if named != [f"{service}.{place}.Volume"]:
            wrong.append(f"{what}: the note is {note}")
        until(lambda: _volume(ctx, service, place), 50, f"{what}, in the files")

    ctx.rbx("ba", "Workspace", "-n", "Hum", "-c", "Sound", "-I", "Props", "-p", "Volume=50", timeout=60)
    stands("Workspace", "Props.Hum", "a new sound")
    ctx.luau("workspace.Props.Hum.Looped = true return true")
    until(lambda: ctx.rbx("bg", "Workspace", "Props.Hum", "Looped", ok=None, timeout=60).json, True, "what Studio changed beside it")
    stands("Workspace", "Props.Hum", "a sound that Studio changed since")
    ctx.rbx("rn", "Workspace", "Tone", "-i", "Props.Hum", timeout=60)
    stands("Workspace", "Props.Tone", "a renamed sound")
    ctx.rbx("mv", "Workspace.Props.Tone", "ReplicatedStorage", timeout=60)
    stands("ReplicatedStorage", "Tone", "a moved sound")
    ctx.luau("game.ReplicatedStorage.Tone.Name = 'Chime' return true")
    until(lambda: _volume(ctx, "ReplicatedStorage", "Chime") is not None, True, "the name of Studio")
    stands("ReplicatedStorage", "Chime", "a sound that Studio renamed")
    ctx.rbx("lof", timeout=60)
    _pull(ctx)
    until(lambda: _volume(ctx, "ReplicatedStorage", "Chime"), 50, "after a pull, in the files")
    ctx.rbx("rm", "ReplicatedStorage", "Chime", ok=None, timeout=60)
    pushed = ctx.rbx("ps", "--yes", ok=None, timeout=120)
    if not pushed.ok or ctx.luau("return game.ReplicatedStorage:FindFirstChild('Chime') ~= nil"):
        wrong.append(f"the removal: {str(pushed.json)[:900]}")
    ctx.expect(not wrong, "; ".join(wrong))


def _volume(ctx: Context, service: str, place: str):
    return ctx.rbx("bg", service, place, "Volume", ok=None, timeout=60).json


def what_leaves_a_folder_that_moves(ctx: Context):
    """SYNC-327: the files take a folder out of another and move that one to another service, or delete it: Studio has
    both with all they hold, by a push, by Live Sync that starts and by Live Sync that runs."""
    wrong = []
    there = """local all = {}
for _, service in { game.ReplicatedStorage, game.ServerStorage } do
    for _, at in service:GetDescendants() do
        if string.match(at.Name, "^Out") then table.insert(all, at:GetFullName()) end
    end
end
table.sort(all) return table.concat(all, " ")"""
    for how in ("ps", "lon", "live"):
        for goes in ("moves", "is removed"):
            _offline(ctx)
            _pull(ctx)
            ctx.luau("""local function put(name, class, parent) local made = Instance.new(class) made.Name = name made.Parent = parent return made end
local box = put("OutBox", "Folder", put("OutTop", "Folder", game.ReplicatedStorage))
local kit = put("OutKit", "Folder", box)
put("OutPart", "Part", kit) put("OutCode", "ModuleScript", kit) put("OutDeep", "Part", put("OutIn", "Folder", kit)) put("OutSide", "Part", box) return true""")
            _pull(ctx)
            if how == "live":
                ctx.rbx("lon", "--wait", "60", timeout=200)
            ctx.rbx("mv", "ReplicatedStorage.OutTop.OutBox.OutKit", "ReplicatedStorage", timeout=60)
            if goes == "moves":
                ctx.rbx("mv", "ReplicatedStorage.OutTop.OutBox", "ServerStorage", timeout=60)
            else:
                ctx.rbx("rm", "ReplicatedStorage", "OutTop.OutBox", timeout=60)
            if how == "ps":
                ctx.rbx("ps", "--yes", timeout=120)
            elif how == "lon":
                ctx.rbx("lon", "--wait", "60", timeout=200)
            else:
                ctx.rbx("lst", "--wait", "60", timeout=120)
            kit = "ReplicatedStorage.OutKit"
            expected = [kit, f"{kit}.OutCode", f"{kit}.OutIn", f"{kit}.OutIn.OutDeep", f"{kit}.OutPart", "ReplicatedStorage.OutTop"]
            if goes == "moves":
                expected += ["ServerStorage.OutBox", "ServerStorage.OutBox.OutSide"]
            expected = " ".join(sorted(expected))
            end = time.monotonic() + 10
            while (found := ctx.luau(there)) != expected and time.monotonic() < end:
                time.sleep(0.2)
            if found != expected:
                wrong.append(f"{how}, the folder {goes}: {found}")
            _offline(ctx)
            ctx.luau("for _, service in { game.ReplicatedStorage, game.ServerStorage } do for _, at in service:GetChildren() do if string.match(at.Name, '^Out') then at:Destroy() end end end return true")
            _pull(ctx)
    ctx.expect(not wrong, "; ".join(wrong))


def a_file_that_holds_a_model(ctx: Context):
    """SYNC-322: a .model.json file that loses and gains children changes those in Studio, and what Studio alone has
    below the model and beside it stays."""
    _offline(ctx)
    ctx.write("renium.project.jsonc", """{ "schemaVersion": 1, "syncRules": [{ "pattern": "**/*.model.json", "use": "model-json", "suffix": ".model.json" }] }""")
    gate = "src/ReplicatedStorage/Gate.model.json"
    ctx.write(gate, """{ "className": "Model", "children": [{ "name": "Door", "className": "Part" }, { "name": "Post", "className": "Part" }] }""")
    _push(ctx)
    _pull(ctx)
    names = """local names = {} for _, child in game.ReplicatedStorage.Gate:GetChildren() do names[#names + 1] = child.Name end table.sort(names)
        return { names, game.ReplicatedStorage:FindFirstChild("Beside") ~= nil }"""
    ctx.expect(ctx.luau(names) == [["Door", "Post"], False], f"the model of the file: {ctx.luau(names)}")
    ctx.luau("""local storage = game.ReplicatedStorage Instance.new("Folder", storage.Gate).Name = "Only" Instance.new("Folder", storage).Name = "Beside" return true""")
    ctx.write(gate, ctx.read(gate).replace('"Door"', '"Bar"'))
    _push(ctx)
    ctx.expect(ctx.luau(names) == [["Bar", "Only", "Post"], True], f"after the edit: {ctx.luau(names)}")


def a_class_studio_does_not_know(ctx: Context):
    """SYNC-324: a push with an instance of a class Studio does not know or cannot make names that class, leaves Studio
    as it was and goes through once the files have another."""
    _offline(ctx)
    ctx.write("renium.project.jsonc", """{ "schemaVersion": 1, "syncRules": [{ "pattern": "**/*.model.json", "use": "model-json", "suffix": ".model.json" }] }""")
    _pull(ctx)
    gate = "src/ReplicatedStorage/Gate.model.json"
    there = 'local gate = game.ReplicatedStorage:FindFirstChild("Gate") return { gate ~= nil and gate:FindFirstChild("Odd") ~= nil, gate ~= nil and gate:FindFirstChild("Even") ~= nil }'
    made = """{ "className": "Model", "children": [{ "name": "Odd", "className": "CLASS" }, { "name": "Even", "className": "Part" }] }"""
    for unknown in ("NoSuchClass", "BasePart"):
        ctx.write(gate, made.replace("CLASS", unknown))
        pushed = ctx.rbx("ps", "--yes", ok=None, timeout=240)
        ctx.expect(not pushed.ok and unknown in pushed.error, f"{unknown}: the push names what Studio cannot make: {pushed.error} {str(pushed.json)[:1500]}")
        ctx.expect(ctx.luau(there) == [False, False], f"{unknown}: nothing of it is in Studio: {ctx.luau(there)}")
    ctx.write(gate, made.replace("CLASS", "Part"))
    _push(ctx)
    ctx.expect(ctx.luau(there) == [True, True], f"with a class it knows both are there: {ctx.luau(there)}")


def a_missing_store_for_several(ctx: Context):
    """SYNC-325: several commands at once that need a store the files lack bring it from Studio once, none says that
    this failed, and the store has what Studio holds and all that they add."""
    _offline(ctx)
    ctx.luau("""local folder = Instance.new("Folder") folder.Name = "Held" folder.Parent = game.ServerStorage return true""")
    _pull(ctx)
    env = dict(os.environ, RENIUM_PLACE=str(ctx.root / ctx.place))
    for turn in range(4):
        (ctx.root / "instances/ServerStorage.renium").unlink()
        adds = [[RBX, "ba", "ServerStorage", "-n", f"Made{turn}_{at}", "-c", "Folder", "--no-parent"] for at in range(12)]
        running = [subprocess.Popen(add, cwd=ctx.root, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, encoding="utf-8", errors="replace") for add in adds]
        told = [process.communicate(timeout=120)[0] for process in running]
        ctx.expect(all(process.returncode == 0 for process in running), f"turn {turn}: all are added: {told}")
        ctx.expect(not any("failed" in text for text in told), f"turn {turn}: none tells of a pull that failed: {told}")
        _push(ctx)
        names = ctx.luau("local names = {} for _, child in game.ServerStorage:GetChildren() do names[#names + 1] = child.Name end return names")
        lacks = [name for name in ("Held", *(f"Made{turn}_{at}" for at in range(12))) if name not in names]
        ctx.expect(not lacks, f"turn {turn}: a push brings all to Studio, which lacks {lacks} and has {names}")


PAGE = """<!doctype html><html><head><style>body { margin: 0 } #shop { position: absolute; left: 200px; top: 100px; width: 400px;
height: 300px; background: #204060; border-radius: 12px } h1 { margin: 20px; font-size: 40px; color: #fff } button { position: absolute;
left: 50px; top: 200px; width: 300px; height: 60px; background: #ff8000; border: 0 }</style></head><body><div id="shop"><h1>Shop</h1>
<button>Buy</button></div></body></html>"""


def a_page_becomes_an_interface(ctx: Context):
    """SYNC-319: mip StarterGui -m PAGE.html --push makes a ScreenGui in Scale of an HTML page: its boxes, texts and
    colors stand in the files and in Studio."""
    _offline(ctx)
    _pull(ctx)
    ctx.write("Shop.html", PAGE)
    made = ctx.rbx("mip", "StarterGui", "-m", "Shop.html", "--push", ok=None, timeout=180)
    if sys.platform == "linux" and "not installed" in str(made.error):
        raise ScenarioSkip("the fonts of an installed Studio are not here")
    ctx.expect(made.ok, f"mip: {made.error}")
    told = ctx.luau("""local gui, texts, back, offsets = game.StarterGui:FindFirstChild("Shop"), {}, {}, 0
        for _, item in gui:GetDescendants() do
            if item:IsA("TextLabel") or item:IsA("TextButton") then if item.Text ~= "" then texts[#texts + 1] = item.Text end end
            if item:IsA("GuiObject") and item.BackgroundTransparency < 1 then back[#back + 1] = item.BackgroundColor3:ToHex() end
            if item:IsA("GuiObject") and item.Size.X.Offset ~= 0 then offsets += 1 end
        end table.sort(texts) return { gui.ClassName, texts, back, offsets }""")
    ctx.expect(told[0] == "ScreenGui" and told[1] == ["Buy", "Shop"], f"the texts of the page: {told}")
    ctx.expect("204060" in told[2] and "ff8000" in told[2] and told[3] == 0, f"its colors, in Scale: {told}")
    _alike(ctx, "a page that became an interface")


SCENARIOS = [
    Scenario("SYNC-301", "files that are there go", "small", files_that_are_there_go),
    Scenario("SYNC-302", "values saved under other names", "small", values_saved_under_other_names),
    Scenario("SYNC-303", "an image is cleared", "small", an_image_is_cleared),
    Scenario("SYNC-304", "what Studio never saves", "small", what_studio_never_saves),
    Scenario("SYNC-305", "below an empty name", "small", below_an_empty_name),
    Scenario("SYNC-306", "another class in place", "small", another_class_in_place),
    Scenario("SYNC-307", "clock beside an import", "small", clock_beside_an_import),
    Scenario("SYNC-308", "a world into an empty place", "small", a_world_into_an_empty_place),
    Scenario("SYNC-309", "terrain both ways", "small", terrain_both_ways),
    Scenario("SYNC-310", "joined parts follow", "small", joined_parts_follow),
    Scenario("SYNC-311", "namesakes from two places", "small", namesakes_from_two_places),
    Scenario("SYNC-312", "a push that is cut off", "small", a_push_that_is_cut_off),
    Scenario("SYNC-313", "compared with Studio", "small", compared_with_studio),
    Scenario("SYNC-314", "a union takes its shapes", "small", a_union_takes_its_shapes),
    Scenario("SYNC-315", "the files' own work", "small", the_files_own_work),
    Scenario("SYNC-316", "conflicts one by one", "small", conflicts_decided_one_by_one),
    Scenario("SYNC-317", "chosen values and instances", "small", chosen_values_and_instances),
    Scenario("SYNC-318", "a script that is no Luau", "small", a_script_that_is_no_luau),
    Scenario("SYNC-319", "a page becomes an interface", "small", a_page_becomes_an_interface),
    Scenario("SYNC-320", "a linked file goes alone", "small", a_linked_file_goes_alone, exclusive=True),  # reads the log all sessions share
    Scenario("SYNC-321", "what filters keep out of a push", "small", what_filters_keep_out_of_a_push),
    Scenario("SYNC-322", "a file that holds a model", "small", a_file_that_holds_a_model),
    Scenario("SYNC-526", "a whole service beside filters", "small", a_whole_service_beside_filters),
    Scenario("SYNC-528", "a folder without its record", "small", a_folder_without_its_record),
    Scenario("SYNC-527", "a model that gets another scale", "small", a_model_that_gets_another_scale),
    Scenario("SYNC-323", "filters under Live Sync", "small", filters_under_live_sync),
    Scenario("SYNC-324", "a class Studio does not know", "small", a_class_studio_does_not_know),
    Scenario("SYNC-325", "a missing store for several", "small", a_missing_store_for_several),
    Scenario("SYNC-326", "a clamped value under Live Sync", "small", a_clamped_value_under_live_sync),
    Scenario("SYNC-327", "what leaves a folder that moves", "small", what_leaves_a_folder_that_moves),
]
