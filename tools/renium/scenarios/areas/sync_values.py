"""Push and pull of what only a real Studio can show (matrix section O of scenarios/matrix/sync.md, rows
SYNC-301 upward): values Studio saves under other names, whole worlds both ways, terrain, joined parts, and
pushes that are cut off."""

from __future__ import annotations

import difflib
import json
import os
import subprocess
import time
from pathlib import Path

from run import RBX, Context, Scenario

MAIN = "src/ServerScriptService/Main.server.luau"
UTIL = "src/ReplicatedStorage/Shared/Util.luau"
WORKSPACE = "instances/Workspace.renium"


def _offline(ctx: Context):
    ctx.open_studio()
    ctx.rbx("lof", ok=None, timeout=60)


def _pull(ctx: Context):
    return ctx.rbx("pl", timeout=180)


def _push(ctx: Context, *args: str):
    pushed = ctx.rbx("ps", *args, "--yes", ok=None, timeout=240)
    if not pushed.ok:
        log = Path.home() / ".renium" / "logs" / "daemon.log"
        told = log.read_text(encoding="utf-8", errors="replace")[-60000:] if log.exists() else ""
        told = "\n".join(line[:400] for line in told.splitlines() if " [renium] " in line and "native capture" not in line)[-4000:]
        ctx.expect(False, f"ps {' '.join(args)}: {pushed.error}; Renium's log ends with: {told}")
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
    """SYNC-312: a push whose Renium is killed at any moment leaves a place that the next command works in at
    once: nothing is there twice or half, and the next push ends with what the files hold."""
    _offline(ctx)
    _pull(ctx)
    count = "return { #workspace:GetDescendants(), #workspace.Many:GetChildren(), workspace.Gravity, game.ServerScriptService.Main.Source }"
    for turn, wait in enumerate((0.15, 0.4, 0.8, 1.4)):
        batch = [] if turn else [{"op": "add", "parent": "Workspace", "name": "Many", "class": "Folder"}]
        batch += [{"op": "add", "parent": "Workspace.Many", "name": f"Turn{turn}_{at}", "class": "Part", "props": {"Anchored": True, "Position": [at, 90 + turn, 0]}} for at in range(1500)]
        ctx.rbx("ba", "--batch", "-", stdin=json.dumps(batch), timeout=120)
        ctx.rbx("bs", "Workspace", "-p", "Gravity", "--num", str(100 + turn), timeout=60)
        ctx.write(MAIN, f'print("turn {turn}")\n')
        pid, env = _daemon_pid(ctx), dict(os.environ, RENIUM_PLACE=str(ctx.root / ctx.place))
        push = subprocess.Popen([RBX, "--output-mode", "json", "ps", "--yes"], cwd=ctx.root, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        time.sleep(wait)
        if os.name == "nt":
            subprocess.run(["taskkill", "/F", "/PID", str(pid)], capture_output=True, timeout=30)
        else:
            os.kill(pid, 9)
        push.wait(timeout=120)
        started = time.monotonic()
        _push(ctx)
        ctx.expect(time.monotonic() - started < 60, f"the push after one that was cut off at {wait} s took {time.monotonic() - started:.0f} s")
        told = ctx.luau(count)
        ctx.expect(told[1] == 1500 * (turn + 1) and told[2] == 100 + turn and f"turn {turn}" in told[3], f"cut off at {wait} s: {told}")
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
]
