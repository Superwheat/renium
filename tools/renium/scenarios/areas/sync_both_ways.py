"""Everything a place can hold goes both ways in a real Studio: a pull brings it
into the files, a push of these files gives Studio the same again, and the next
pull finds nothing new (matrix/sync.md, SYNC-410 on)."""

from __future__ import annotations

import difflib
import os
import re
import shutil
import sys
import time
from pathlib import Path

from run import Context, Scenario, ScenarioSkip

WORKSPACE = "instances/Workspace.renium"
STORAGE = "instances/ReplicatedStorage.renium"

# Every property Studio lets a script read, of all that stands below `Kept` in
# the named containers, in the order Studio has it, and of the named services.
# Left out is what no file can give: ids, and what the engine works out while
# it runs.
SHOWN = r"""
local containers, services = { __CONTAINERS__ }, { __SERVICES__ }
local reflection = game:GetService("ReflectionService")
local unheld = { UniqueId = 1, HistoryId = 1, Parent = 1, ClassName = 1, DataCost = 1, RobloxLocked = 1, Name = 1,
	AssemblyLinearVelocity = 1, AssemblyAngularVelocity = 1, AssemblyCenterOfMass = 1, AssemblyMass = 1, ResizeIncrement = 1,
	TimeLength = 1, IsLoaded = 1, PlaybackLoudness = 1, TimePosition = 1, Capabilities = 1, TextBounds = 1, DistributedGameTime = 1, NearPlaneZ = 1 }
local function round(x: number): string
	return if math.abs(x) < 1e6 then tostring(math.round(x * 1000) / 1000 + 0) else string.format("%.6g", x)
end
local function rounds(...: number): string
	local all = { ... } :: { any }
	for index, x in all do all[index] = round(x) end
	return table.concat(all, ",")
end
local function shown(value: any): string
	local kind = typeof(value)
	if kind == "number" then return round(value)
	elseif kind == "CFrame" then return rounds(value:GetComponents())
	elseif kind == "Vector3" then return rounds(value.X, value.Y, value.Z)
	elseif kind == "Vector2" then return rounds(value.X, value.Y)
	elseif kind == "Color3" then return rounds(value.R, value.G, value.B)
	elseif kind == "Instance" then return value:GetFullName()
	elseif kind == "Content" then return tostring(value.SourceType) .. tostring(value.Uri)
	elseif kind == "NumberSequence" then
		local all = {}
		for _, point in value.Keypoints do table.insert(all, rounds(point.Time, point.Value, point.Envelope)) end
		return table.concat(all, " ")
	elseif kind == "ColorSequence" then
		local all = {}
		for _, point in value.Keypoints do table.insert(all, round(point.Time) .. ":" .. shown(point.Value)) end
		return table.concat(all, " ")
	elseif kind == "table" then
		local all = {}
		for key, held in value do table.insert(all, tostring(key) .. "=" .. shown(held)) end
		table.sort(all)
		return table.concat(all, " ")
	end
	return tostring(value)
end
local names = {}
local function propertiesOf(class: string): { string }
	if names[class] == nil then
		names[class] = {}
		for _, property in reflection:GetPropertiesOfClass(class) do
			if unheld[property.Name] == nil and (class ~= "ViewportFrame" or property.Name ~= "CurrentCamera") then table.insert(names[class], property.Name) end
		end
	end
	return names[class]
end
local all = {}
local function walk(instance: any, path: string, alone: boolean?)
	local held = {}
	for _, name in propertiesOf(instance.ClassName) do
		local isRead, value = pcall(function() return instance[name] end)
		if isRead then held[name] = shown(value) end
	end
	for name, value in instance:GetAttributes() do held["@" .. name] = typeof(value) .. " " .. shown(value) end
	local tags = instance:GetTags()
	table.sort(tags)
	held["#"] = table.concat(tags, ",")
	__MORE__
	all[path] = held
	if alone then return end
	for index, child in instance:GetChildren() do
		walk(child, `{path}/{index}.{child.Name}:{child.ClassName}`)
	end
end
for _, container in containers do
	local kept = container:FindFirstChild("Kept")
	if kept then walk(kept, container.Name) end
end
for _, service in services do walk(service, `{service.Name} itself`, true) end
return all
"""

MAKE = """
local function make(class: string, parent: any, properties: any): any
	local instance = Instance.new(class) :: any
	instance.Name = class
	for name, value in properties do instance[name] = value end
	instance.Parent = parent
	return instance
end
local function kept(container: Instance): Folder
	return make("Folder", container, { Name = "Kept" })
end
"""


def _difference(one: dict, other: dict) -> str:
    """What `other` has otherwise than `one`, in words."""
    told = [f"{path} is gone" for path in one if path not in other] + [f"{path} is new" for path in other if path not in one]
    for path in one:
        for name in sorted(set(one[path]) | set(other.get(path, one[path]))):
            values = one[path].get(name), other.get(path, one[path]).get(name)
            if values[0] != values[1]:
                told.append(f"{path} {name}: {values[0]} became {values[1]}")
    return f"{len(told)} differences: " + "; ".join(told[:12]) if told else ""


def _store_changes(ctx: Context, before: str, store: str) -> str:
    """What a store holds otherwise than it did before. Studio gives an instance that a push creates an ID of its own,
    which what refers to it names too."""
    compared = ctx.rbx("cmp", before, store, "--full", ok=None)
    if compared.get("matches") is not True:
        return compared.stdout[:3000] or str(compared.error)
    texts = [re.sub(r"(?<= |\()(?:[0-9a-f]{32}|debug:0_\d+)\b|(?<=debugId: \")0_\d+", "ID", ctx.rbx("vc-textconv", file, json_mode=False).stdout) for file in (before, store)]
    texts = [[line for one in sorted(re.split(r"\n(?! )", text)) for line in one.splitlines()] for text in texts]
    return "\n".join(list(difflib.unified_diff(*texts, lineterm="", n=1))[:40])


def _pull_finds_nothing(ctx: Context, when: str):
    """A pull that has nothing to bring; what it brought all the same is told by its stores before and after."""
    before = ctx.root / ".before"
    shutil.rmtree(before, ignore_errors=True)
    shutil.copytree(ctx.root / "instances", before / "instances")
    changed = ctx.rbx("pl", timeout=180).get("changedPaths") or []
    told = [_store_changes(ctx, f".before/{path}", path) if path.endswith(".renium") and (before / path).exists() else path for path in changed]
    shutil.rmtree(before)
    ctx.expect(not any(told), f"{when} found news: " + " ".join(told))


def _waited(ctx: Context, holds, otherwise: str):
    deadline = time.monotonic() + 30
    while not holds():
        ctx.expect(time.monotonic() < deadline, otherwise)
        time.sleep(0.3)


def _there_and_back(ctx: Context, containers: list[str], build: str, change: str, more: str = "", clear: str = "", settings: tuple = ()):
    """Builds it in Studio, pulls, changes every kind of it in Studio, pulls, takes all of it out of Studio and pushes
    it anew: Studio has to hold the changed state. Then it pushes the first files, and these anew as well: Studio has to
    hold the first state each time."""
    services = ", ".join(f'game:GetService("{name}")' for name in containers)
    alone = ", ".join(f'game:GetService("{name}")' for name in settings)
    shown = SHOWN.replace("__CONTAINERS__", services).replace("__SERVICES__", alone).replace("__MORE__", more)
    gone = f"for _, container in {{ {services} }} do local kept = container:FindFirstChild('Kept') if kept then kept:Destroy() end end {clear} return true"
    folders = ["instances", "src"]
    ctx.open_studio()
    try:
        ctx.luau(MAKE + build + "\nreturn true")
        first = ctx.luau(shown)
        ctx.expect(len(first) > 1, f"nothing was built: {first}")
        ctx.rbx("pl", timeout=180)
        _pull_finds_nothing(ctx, "a second pull")
        for folder in folders:
            shutil.copytree(ctx.root / folder, ctx.root / ".first" / folder)
        ctx.luau(change + "\nreturn true")
        second = ctx.luau(shown)
        ctx.expect(_difference(first, second) != "", "the change in Studio changed nothing")
        ctx.rbx("pl", timeout=180)
        ctx.luau(gone)
        ctx.rbx("ps", "--yes", "--replace-studio", timeout=240)
        lost = _difference(second, ctx.luau(shown))
        ctx.expect(not lost, f"the pulled edits, pushed anew: {lost}")
        for folder in folders:
            shutil.rmtree(ctx.root / folder)
            shutil.copytree(ctx.root / ".first" / folder, ctx.root / folder)
        ctx.rbx("ps", "--yes", timeout=240)
        lost = _difference(first, ctx.luau(shown))
        ctx.expect(not lost, f"the pushed edits: {lost}")
        ctx.luau(gone)
        ctx.rbx("ps", "--yes", "--replace-studio", timeout=240)
        lost = _difference(first, ctx.luau(shown))
        ctx.expect(not lost, f"pushed anew: {lost}")
        _pull_finds_nothing(ctx, "a pull after the push")
    finally:
        shutil.rmtree(ctx.root / ".first", ignore_errors=True)
        ctx.luau(gone)


def values_of_every_type(ctx: Context):
    """SYNC-410: properties and attributes of every type, on parts, effects, sounds and value objects."""
    _there_and_back(ctx, ["ReplicatedStorage", "Workspace"], r"""
local storage, world = kept(game.ReplicatedStorage), kept(workspace)
local block = make("Part", world, { Name = "Block", Anchored = true, Size = Vector3.new(1.234, 5, 0.05),
	CFrame = CFrame.new(10.123, 20, -30.5) * CFrame.Angles(0.3, 1.1, -2), Color = Color3.fromRGB(12, 200, 99),
	Material = Enum.Material.Neon, Transparency = 0.35, Reflectance = 0.1, CanCollide = false, CanTouch = false,
	CastShadow = false, Massless = true, RootPriority = 3, Shape = Enum.PartType.Cylinder, Locked = true,
	TopSurface = Enum.SurfaceType.Studs, PivotOffset = CFrame.new(0, 1, 0) * CFrame.Angles(0, 0.5, 0),
	CustomPhysicalProperties = PhysicalProperties.new(0.7, 0.3, 0.5, 1, 2) })
for name, value in {
	Text = "grüße\n\"zwei\"\t日本", Empty = "", Number = 0.1, Large = 9007199254740991, Negative = -1e-7, Yes = true, No = false,
	Vector = Vector3.new(1, -2, 3.5), Flat = Vector2.new(0.25, 9), Place = CFrame.new(1, 2, 3) * CFrame.Angles(0.1, 0.2, 0.3),
	Scale = UDim.new(0.5, 12), Scales = UDim2.new(0.5, 12, 1, -3), Color = Color3.new(0.3, 0.7, 0.1),
	Brick = BrickColor.new("Bright red"), Range = NumberRange.new(1, 2.5), Box = Rect.new(1, 2, 3, 4),
	Fade = NumberSequence.new({ NumberSequenceKeypoint.new(0, 1, 0.25), NumberSequenceKeypoint.new(1, 0) }),
	Rainbow = ColorSequence.new(Color3.new(1, 0, 0), Color3.new(0, 0, 1)),
	Face = Font.new("rbxasset://fonts/families/GothamSSm.json", Enum.FontWeight.Bold, Enum.FontStyle.Italic),
	Kind = Enum.Material.Grass,
} do block:SetAttribute(name, value) end
for _, tag in { "One", "two words" } do block:AddTag(tag) end
make("ParticleEmitter", block, { Rate = 7.5, Lifetime = NumberRange.new(1, 3), SpreadAngle = Vector2.new(10, 45),
	Color = ColorSequence.new({ ColorSequenceKeypoint.new(0, Color3.new(1, 0, 0)), ColorSequenceKeypoint.new(0.4, Color3.new(0, 1, 0)), ColorSequenceKeypoint.new(1, Color3.new(0, 0, 1)) }),
	Size = NumberSequence.new({ NumberSequenceKeypoint.new(0, 1, 0.5), NumberSequenceKeypoint.new(0.5, 3), NumberSequenceKeypoint.new(1, 0) }),
	EmissionDirection = Enum.NormalId.Left, LockedToPart = true, Enabled = false })
make("SpotLight", block, { Brightness = 3.5, Angle = 33, Face = Enum.NormalId.Back, Shadows = true, Color = Color3.new(0.3, 0.2, 0.1) })
make("SpecialMesh", block, { MeshType = Enum.MeshType.Sphere, Scale = Vector3.new(2, 1, 0.5), Offset = Vector3.new(0, 1, 0), VertexColor = Vector3.new(1, 0.5, 0) })
make("Handles", block, { Adornee = block, Faces = Faces.new(Enum.NormalId.Top, Enum.NormalId.Left) })
make("ArcHandles", block, { Axes = Axes.new(Enum.Axis.X, Enum.Axis.Z) })
make("Highlight", block, { FillTransparency = 0.25, OutlineColor = Color3.new(1, 0, 1), DepthMode = Enum.HighlightDepthMode.Occluded })
make("ClickDetector", block, { MaxActivationDistance = 12 })
make("ProximityPrompt", block, { ActionText = "Take", HoldDuration = 0.5, KeyboardKeyCode = Enum.KeyCode.F, RequiresLineOfSight = false })
make("Sound", block, { Volume = 0.3, PlaybackSpeed = 1.5, Looped = true, RollOffMode = Enum.RollOffMode.Linear, RollOffMaxDistance = 77 })
make("WedgePart", world, { Anchored = true, Position = Vector3.new(0, 50, 0), BrickColor = BrickColor.new("Lime green") })
make("TrussPart", world, { Anchored = true, Position = Vector3.new(0, 60, 0), Style = Enum.Style.NoSupports })
make("SpawnLocation", world, { Anchored = true, Position = Vector3.new(0, 70, 0), Duration = 3, Neutral = false, TeamColor = BrickColor.new("Bright blue"), Enabled = false })
make("StringValue", storage, { Name = "Words", Value = "a\r\nb\0c" })
make("NumberValue", storage, { Name = "Endless", Value = math.huge })
make("NumberValue", storage, { Name = "Exact", Value = 0.1 + 0.2 })
make("IntValue", storage, { Name = "Whole", Value = -9007199254740991 })
make("BoolValue", storage, { Value = true })
make("CFrameValue", storage, { Value = CFrame.new(1, 2, 3) * CFrame.Angles(1, 2, 3) })
make("RayValue", storage, { Value = Ray.new(Vector3.new(1, 2, 3), Vector3.new(0, 5, 0)) })
make("Vector3Value", storage, { Value = Vector3.new(0.1, 0.2, 0.3) })
make("Color3Value", storage, { Value = Color3.new(0.3, 0.7, 0.1) })
make("BrickColorValue", storage, { Value = BrickColor.new("Really black") })
""", r"""
local storage, world = game.ReplicatedStorage.Kept, workspace.Kept
for _, one in world:GetDescendants() do
	if one:IsA("BasePart") then
		one.CFrame *= CFrame.new(0, 3, 0)
		one.Color = Color3.fromRGB(1, 2, 3)
		one.CustomPhysicalProperties = nil
		one.PivotOffset = CFrame.identity
	end
end
local block = world.Block
block.Material, block.Shape, block.Size = Enum.Material.Plastic, Enum.PartType.Block, Vector3.new(2, 2, 2)
for name, value in block:GetAttributes() do block:SetAttribute(name, if name == "Empty" then "filled" elseif name == "No" then true else nil) end
block:RemoveTag("One")
local emitter = block.ParticleEmitter
emitter.Size, emitter.Color, emitter.Lifetime, emitter.SpreadAngle = NumberSequence.new(1), ColorSequence.new(Color3.new()), NumberRange.new(5), Vector2.zero
block.SpotLight.Face, block.SpotLight.Color = Enum.NormalId.Top, Color3.new(1, 1, 1)
block.SpecialMesh.Scale, block.Handles.Faces, block.ArcHandles.Axes = Vector3.one, Faces.new(Enum.NormalId.Back), Axes.new(Enum.Axis.Y)
block.Highlight.FillTransparency, block.ClickDetector.MaxActivationDistance, block.ProximityPrompt.KeyboardKeyCode = 0, 32, Enum.KeyCode.G
block.Sound.RollOffMode, block.Sound.Volume = Enum.RollOffMode.Inverse, 1
world.TrussPart.Style, world.SpawnLocation.TeamColor, world.SpawnLocation.Neutral = Enum.Style.BridgeStyleSupports, BrickColor.new("Bright red"), true
for _, one in storage:GetChildren() do
	local value = (one :: any).Value
	local kind = typeof(value)
	;(one :: any).Value = if kind == "string" then "other" elseif kind == "number" then 5 elseif kind == "boolean" then false
		elseif kind == "CFrame" then CFrame.identity elseif kind == "Ray" then Ray.new(Vector3.zero, Vector3.one)
		elseif kind == "Vector3" then Vector3.zero elseif kind == "Color3" then Color3.new() else BrickColor.new("White")
end
""")


def interfaces_go_both_ways(ctx: Context):
    """SYNC-411: a screen with its layout, fonts, gradients, pictures and a viewport with a camera in it."""
    _there_and_back(ctx, ["StarterGui"], r"""
local gui = make("ScreenGui", kept(game.StarterGui), { DisplayOrder = 4, IgnoreGuiInset = true, ResetOnSpawn = false, ZIndexBehavior = Enum.ZIndexBehavior.Sibling })
local frame = make("Frame", gui, { AnchorPoint = Vector2.new(0.5, 1), Position = UDim2.new(0.5, 3, 1, -8), Size = UDim2.fromScale(0.25, 0.4),
	BackgroundColor3 = Color3.new(0.3, 0.7, 0.1), BackgroundTransparency = 0.15, BorderSizePixel = 0, ClipsDescendants = true, Rotation = 12.5, ZIndex = 3, LayoutOrder = -2, AutomaticSize = Enum.AutomaticSize.Y })
make("UICorner", frame, { CornerRadius = UDim.new(0.2, 4) })
make("UIStroke", frame, { Thickness = 2.5, Color = Color3.new(1, 0.5, 0), LineJoinMode = Enum.LineJoinMode.Miter, Transparency = 0.3 })
make("UIGradient", frame, { Rotation = 45, Offset = Vector2.new(0.1, 0), Transparency = NumberSequence.new(0, 0.5), Color = ColorSequence.new(Color3.new(1, 1, 1), Color3.new(0, 0, 0)) })
make("UIPadding", frame, { PaddingLeft = UDim.new(0, 7), PaddingTop = UDim.new(0.1, 0) })
make("UIListLayout", frame, { Padding = UDim.new(0, 9), FillDirection = Enum.FillDirection.Horizontal, SortOrder = Enum.SortOrder.LayoutOrder, Wraps = true, VerticalFlex = Enum.UIFlexAlignment.Fill })
make("UISizeConstraint", frame, { MaxSize = Vector2.new(300, math.huge), MinSize = Vector2.new(10, 20) })
make("UIAspectRatioConstraint", frame, { AspectRatio = 1.777 })
make("UIScale", frame, { Scale = 1.25 })
local label = make("TextLabel", frame, { Name = "Title", Text = "<b>Grüße</b>\nzwei", RichText = true, TextSize = 21, TextWrapped = true, TextXAlignment = Enum.TextXAlignment.Left,
	FontFace = Font.new("rbxasset://fonts/families/Merriweather.json", Enum.FontWeight.SemiBold, Enum.FontStyle.Italic), TextColor3 = Color3.new(0.3, 0.7, 0.1), LineHeight = 1.2, MaxVisibleGraphemes = 4 })
make("UIFlexItem", label, { FlexMode = Enum.UIFlexMode.Custom, GrowRatio = 2, ShrinkRatio = 0.5 })
make("TextLabel", frame, { Name = "Old", Font = Enum.Font.Arcade, TextScaled = true, Text = "" })
make("TextButton", frame, { AutoButtonColor = false, Modal = true, Selectable = false })
make("TextBox", frame, { PlaceholderText = "name", ClearTextOnFocus = false, MultiLine = true })
make("ImageLabel", frame, { Image = "rbxasset://textures/ui/GuiImagePlaceholder.png", ScaleType = Enum.ScaleType.Slice, SliceCenter = Rect.new(4, 5, 6, 7), SliceScale = 0.5, ImageRectOffset = Vector2.new(3, 4), ImageColor3 = Color3.new(0, 1, 0), ResampleMode = Enum.ResamplerMode.Pixelated })
make("ScrollingFrame", frame, { CanvasSize = UDim2.new(0, 0, 3, 0), ScrollBarThickness = 5, ScrollingDirection = Enum.ScrollingDirection.Y, AutomaticCanvasSize = Enum.AutomaticSize.X })
make("CanvasGroup", frame, { GroupTransparency = 0.5, GroupColor3 = Color3.new(1, 0, 0) })
local view = make("ViewportFrame", frame, { Ambient = Color3.new(0.1, 0.2, 0.3), LightDirection = Vector3.new(0, -1, 0) })
local camera = make("Camera", view, { Name = "Eye", FieldOfView = 33, CFrame = CFrame.lookAt(Vector3.new(0, 5, 9), Vector3.zero) })
view.CurrentCamera = camera
make("Part", view, { Name = "Model", Size = Vector3.new(1, 2, 3) })
frame.NextSelectionLeft, frame.SelectionGroup = label, true
""", r"""
local gui = game.StarterGui.Kept.ScreenGui
gui.DisplayOrder, gui.ResetOnSpawn = 0, true
local frame = gui.Frame
frame.Position, frame.Size, frame.BackgroundColor3, frame.NextSelectionLeft = UDim2.new(), UDim2.fromOffset(5, 5), Color3.new(), nil
frame.UICorner.CornerRadius, frame.UIStroke.LineJoinMode, frame.UIGradient.Transparency = UDim.new(), Enum.LineJoinMode.Round, NumberSequence.new(0)
frame.UIListLayout.VerticalFlex, frame.UISizeConstraint.MaxSize, frame.UIScale.Scale = Enum.UIFlexAlignment.None, Vector2.new(5, 5), 1
frame.Title.FontFace, frame.Title.Text, frame.Title.UIFlexItem.GrowRatio = Font.fromEnum(Enum.Font.Code), "plain", 1
frame.Old.Font, frame.TextButton.Modal, frame.TextBox.PlaceholderText = Enum.Font.Gotham, false, ""
frame.ImageLabel.SliceCenter, frame.ImageLabel.Image, frame.ImageLabel.ScaleType = Rect.new(), "", Enum.ScaleType.Fit
frame.ScrollingFrame.CanvasSize, frame.CanvasGroup.GroupTransparency = UDim2.new(), 0
frame.ViewportFrame.CurrentCamera, frame.ViewportFrame.Eye.FieldOfView = nil, 70
""")


def models_and_joints_go_both_ways(ctx: Context):
    """SYNC-412: models with a scale, a pivot and a primary part, every way to join parts, references between
    services, and the order and the references of instances of one name."""
    _there_and_back(ctx, ["Workspace", "ReplicatedStorage"], r"""
local world, storage = kept(workspace), kept(game.ReplicatedStorage)
local model = make("Model", world, { Name = "Rig", ModelStreamingMode = Enum.ModelStreamingMode.Persistent })
local parts = {}
for index, name in { "Root", "Arm", "Arm", "Arm", "Hand" } do
	parts[index] = make("Part", model, { Name = name, Anchored = index == 1, Size = Vector3.new(1, 2, 1), CFrame = CFrame.new(index * 3, 100, 0) * CFrame.Angles(0, index, 0), Transparency = index / 10 })
end
model.PrimaryPart = parts[1]
model.WorldPivot = CFrame.new(1, 99, 2) * CFrame.Angles(0, 0, 0.5)
make("Motor6D", parts[1], { Part0 = parts[1], Part1 = parts[2], C0 = parts[1].CFrame:ToObjectSpace(parts[2].CFrame), MaxVelocity = 0.25 })
make("Weld", parts[1], { Part0 = parts[1], Part1 = parts[3], C0 = parts[1].CFrame:ToObjectSpace(parts[3].CFrame) })
make("WeldConstraint", parts[1], { Part0 = parts[1], Part1 = parts[4] })
local here = make("Attachment", parts[1], { Name = "Here", CFrame = CFrame.new(0, 1, 0) * CFrame.Angles(0, 0, 1) })
local there = make("Attachment", parts[5], { Name = "There", Visible = true })
make("RigidConstraint", parts[1], { Attachment0 = here, Attachment1 = there, Enabled = false })
make("RopeConstraint", parts[1], { Attachment0 = here, Attachment1 = there, Length = 33, Visible = true, Enabled = false })
make("HingeConstraint", parts[1], { Attachment0 = here, Attachment1 = there, LimitsEnabled = true, LowerAngle = -20, UpperAngle = 70, ActuatorType = Enum.ActuatorType.Servo, TargetAngle = 15, Enabled = false })
make("SpringConstraint", parts[1], { Attachment0 = here, Attachment1 = there, Stiffness = 55, Damping = 3, FreeLength = 2, Enabled = false })
make("AlignPosition", parts[1], { Attachment0 = there, Mode = Enum.PositionAlignmentMode.OneAttachment, Position = Vector3.new(5, 6, 7), Enabled = false })
make("NoCollisionConstraint", parts[1], { Part0 = parts[2], Part1 = parts[5] })
make("Beam", parts[1], { Attachment0 = here, Attachment1 = there, Width0 = 2, CurveSize1 = -4, FaceCamera = true, Transparency = NumberSequence.new(0.2) })
make("Trail", parts[1], { Attachment0 = here, Attachment1 = there, Lifetime = 1.5, WidthScale = NumberSequence.new(1, 0) })
local scaled = make("Model", world, { Name = "Scaled" })
make("Part", scaled, { Anchored = true, CFrame = CFrame.new(50, 100, 0) })
scaled:ScaleTo(1.5)
local tool = make("Tool", storage, { Name = "Sword", Grip = CFrame.new(0, -1, 0) * CFrame.Angles(1, 0, 0), RequiresHandle = true, ToolTip = "sharp" })
make("Part", tool, { Name = "Handle" })
make("Humanoid", make("Model", storage, { Name = "Npc" }), { MaxHealth = 250, Health = 200, WalkSpeed = 9, RigType = Enum.HumanoidRigType.R15, DisplayDistanceType = Enum.HumanoidDisplayDistanceType.None })
make("HumanoidDescription", storage, { HeadColor = Color3.new(0.5, 0.25, 0.125), HeightScale = 1.05, IdleAnimation = 1 })
for index = 1, 4 do make("Folder", storage, { Name = "Same" }):SetAttribute("Index", index) end
local same = storage:GetChildren()
make("ObjectValue", storage, { Name = "Third", Value = same[#same - 1] })
make("ObjectValue", storage, { Name = "Arm", Value = parts[3] })
make("ObjectValue", storage, { Name = "Nothing" })
make("Actor", storage, {})
make("Configuration", storage, {})
make("WorldModel", storage, { Name = "Small" })
""", r"""
local world, storage = workspace.Kept, game.ReplicatedStorage.Kept
local rig = world.Rig
local parts = rig:GetChildren()
rig.PrimaryPart, rig.ModelStreamingMode = parts[5], Enum.ModelStreamingMode.Default
rig.WorldPivot = CFrame.new(0, 90, 0)
local root = rig.Root
root.Motor6D.C0, root.Weld.Part1, root.WeldConstraint.Enabled = CFrame.identity, parts[5], false
root.RopeConstraint.Length, root.HingeConstraint.LimitsEnabled, root.SpringConstraint.Stiffness = 5, false, 0
root.AlignPosition.Position, root.Beam.Attachment1, root.Trail.Lifetime = Vector3.zero, nil, 3
root.NoCollisionConstraint.Part1, root.Here.CFrame = parts[4], CFrame.identity
world.Scaled:ScaleTo(1)
storage.Sword.Grip, storage.Npc.Humanoid.WalkSpeed, storage.HumanoidDescription.HeightScale = CFrame.identity, 16, 1
storage.Third.Value, storage.Arm.Value, storage.Nothing.Value = storage.Same, parts[2], parts[1]
""")


def ground_materials_and_collision_groups_go_both_ways(ctx: Context):
    """SYNC-413: the ground itself with water and its colors, materials of the place, and collision groups."""
    ground = r"""
	if instance == workspace:FindFirstChild("Kept") then
		local region = Region3.new(Vector3.new(-32, -32, -32), Vector3.new(32, 32, 32))
		local materials, occupancies = workspace.Terrain:ReadVoxels(region, 4)
		local solid, kinds, sum = 0, {}, 0
		for x = 1, #materials do
			for y = 1, #materials[x] do
				for z, material in materials[x][y] do
					if material ~= Enum.Material.Air then
						solid += 1
						kinds[material.Name] = (kinds[material.Name] or 0) + 1
						sum += math.round(occupancies[x][y][z] * 255) * (x + 16 * y + 256 * z)
					end
				end
			end
		end
		held["~ground"] = `{solid} {sum} {shown(kinds)}`
		held["~grass"] = shown(workspace.Terrain:GetMaterialColor(Enum.Material.Grass))
		held["~water"] = `{shown(workspace.Terrain.WaterColor)} {shown(workspace.Terrain.WaterWaveSize)}`
		local service = game:GetService("MaterialService")
		held["~brick"] = service:GetBaseMaterialOverride(Enum.Material.Brick)
		local physics, groups = game:GetService("PhysicsService"), {}
		for _, group in physics:GetRegisteredCollisionGroups() do
			table.insert(groups, `{group.name}:{physics:CollisionGroupsAreCollidable(group.name, "Default")}`)
		end
		table.sort(groups)
		held["~groups"] = table.concat(groups, " ")
	end
"""
    _there_and_back(ctx, ["Workspace", "MaterialService"], r"""
local terrain = workspace.Terrain
terrain:FillBall(Vector3.new(0, 0, 0), 12, Enum.Material.Grass)
terrain:FillBlock(CFrame.new(16, -8, 0), Vector3.new(16, 8, 16), Enum.Material.Water)
terrain:FillCylinder(CFrame.new(-16, 0, -8), 12, 6, Enum.Material.Basalt)
terrain:SetMaterialColor(Enum.Material.Grass, Color3.fromRGB(10, 20, 30))
terrain.WaterColor, terrain.WaterWaveSize = Color3.fromRGB(200, 100, 50), 0.35
make("MaterialVariant", kept(game:GetService("MaterialService")), { Name = "Old Brick", BaseMaterial = Enum.Material.Brick, StudsPerTile = 7.5, MaterialPattern = Enum.MaterialPattern.Organic, CustomPhysicalProperties = PhysicalProperties.new(2, 0.5, 0.25) })
game:GetService("MaterialService"):SetBaseMaterialOverride(Enum.Material.Brick, "Old Brick")
local physics = game:GetService("PhysicsService")
physics:RegisterCollisionGroup("Ghosts")
physics:CollisionGroupSetCollidable("Ghosts", "Default", false)
make("Part", kept(workspace), { Anchored = true, CollisionGroup = "Ghosts", Material = Enum.Material.Brick, MaterialVariant = "Old Brick", Position = Vector3.new(0, 90, 0) })
""", r"""
local terrain = workspace.Terrain
terrain:FillBall(Vector3.new(0, 8, 0), 8, Enum.Material.Snow)
terrain:SetMaterialColor(Enum.Material.Grass, Color3.fromRGB(90, 90, 90))
terrain.WaterColor, terrain.WaterWaveSize = Color3.new(), 0.1
local materials = game:GetService("MaterialService")
materials.Kept["Old Brick"].StudsPerTile = 3
materials:SetBaseMaterialOverride(Enum.Material.Brick, "")
game:GetService("PhysicsService"):CollisionGroupSetCollidable("Ghosts", "Default", true)
workspace.Kept.Part.CollisionGroup, workspace.Kept.Part.MaterialVariant = "Default", ""
""", more=ground, clear="""
workspace.Terrain:Clear() game:GetService('MaterialService'):SetBaseMaterialOverride(Enum.Material.Brick, '')
pcall(function() game:GetService('PhysicsService'):UnregisterCollisionGroup('Ghosts') end)""")


def what_only_its_own_functions_read_goes_both_ways(ctx: Context):
    """SYNC-414: animations by keyframes and by curves, translations, and scripts with their flags."""
    more = r"""
	if instance:IsA("LocalizationTable") then
		for _, entry in instance:GetEntries() do held["~" .. entry.Key] = shown(entry) end
	elseif instance:IsA("FloatCurve") then
		for index, key in instance:GetKeys() do held["~" .. index] = `{rounds(key.Time, key.Value)} {key.Interpolation} {key.LeftTangent} {key.RightTangent}` end
	elseif instance:IsA("RotationCurve") then
		for index, key in instance:GetKeys() do held["~" .. index] = `{round(key.Time)} {shown(key.Value)} {key.Interpolation}` end
	elseif instance:IsA("MarkerCurve") then
		for index, marker in instance:GetMarkers() do held["~" .. index] = shown(marker) end
	end
"""
    _there_and_back(ctx, ["ReplicatedStorage"], r"""
local storage = kept(game.ReplicatedStorage)
local sequence = make("KeyframeSequence", storage, { Loop = false, Priority = Enum.AnimationPriority.Action3, AuthoredHipHeight = 1.5 })
for index = 0, 2 do
	local frame = make("Keyframe", sequence, { Name = "At" .. index, Time = index / 3 })
	local root = make("Pose", frame, { Name = "Root", CFrame = CFrame.Angles(index, 0, 0), Weight = 0 })
	make("Pose", root, { Name = "Arm", CFrame = CFrame.new(0, index, 0), EasingStyle = Enum.PoseEasingStyle.Cubic, EasingDirection = Enum.PoseEasingDirection.Out })
	make("NumberPose", root, { Name = "Smile", Value = index / 2 })
	make("KeyframeMarker", frame, { Name = "Step", Value = "left" })
end
local curves = make("CurveAnimation", storage, { Priority = Enum.AnimationPriority.Movement, Loop = true })
local curve = make("FloatCurve", curves, { Name = "Height" })
local ease = FloatCurveKey.new(0.5, 3, Enum.KeyInterpolationMode.Cubic)
ease.LeftTangent, ease.RightTangent = 1.5, -2
curve:SetKeys({ FloatCurveKey.new(0, 1, Enum.KeyInterpolationMode.Linear), ease, FloatCurveKey.new(1, 0, Enum.KeyInterpolationMode.Constant) })
local turn = make("RotationCurve", curves, { Name = "Turn" })
turn:InsertKey(RotationCurveKey.new(0, CFrame.identity, Enum.KeyInterpolationMode.Linear))
turn:InsertKey(RotationCurveKey.new(1, CFrame.Angles(0, 2, 0), Enum.KeyInterpolationMode.Cubic))
make("MarkerCurve", curves, { Name = "Marks" }):InsertMarkerAtTime(0.25, "hit")
make("LocalizationTable", storage, { SourceLocaleId = "en-us" }):SetEntries({
	{ Key = "Hello", Source = "Hello", Context = "", Example = "a greeting", Values = { ["en-us"] = "Hello", de = "Grüße", ja = "こんにちは" } },
	{ Key = "Bye", Source = "Bye", Context = "Shop.Close", Example = "", Values = { de = "Tschüss, \"du\"" } },
})
for name, context in { Old = "Legacy", Here = "Server", There = "Client", Tool = "Plugin" } do
	make("Script", storage, { Name = name, RunContext = (Enum.RunContext :: any)[context], Enabled = name == "Old", Source = `print("{name}")\n` })
end
make("LocalScript", storage, { Enabled = false, Source = "-- grüße\r\nreturn" })
make("ModuleScript", storage, { Name = "a.b c", Source = "return {\n\tone = 1,\n}" })
make("ModuleScript", make("ModuleScript", storage, { Name = "Outer", Source = "return script.Inner" }), { Name = "Inner", Source = "" })
make("Animation", storage, { AnimationId = "rbxassetid://507766666" })
""", r"""
local storage = game.ReplicatedStorage.Kept
storage.KeyframeSequence.Priority = Enum.AnimationPriority.Idle
for _, one in storage.KeyframeSequence:GetDescendants() do
	if one:IsA("Pose") then one.CFrame, one.EasingStyle = CFrame.new(1, 1, 1), Enum.PoseEasingStyle.Bounce elseif one:IsA("KeyframeMarker") then one.Value = "right" end
end
storage.CurveAnimation.Height:SetKeys({ FloatCurveKey.new(0, 9, Enum.KeyInterpolationMode.Constant) })
storage.CurveAnimation.Turn:SetKeys({})
storage.CurveAnimation.Marks:InsertMarkerAtTime(0.75, "miss")
storage.LocalizationTable:SetEntries({ { Key = "Hello", Source = "Hi", Context = "", Example = "", Values = { de = "Hallo" } } })
for _, one in storage:GetChildren() do if one:IsA("BaseScript") then one.Enabled = not one.Enabled one.Source ..= "-- more" end end
storage["a.b c"].Source, storage.Outer.Inner.Source = "return 2", "return 3"
""", more=more)


def settings_of_services_go_both_ways(ctx: Context):
    """SYNC-415: what a place sets on its services themselves: light, sound, characters, interface, chat, teams."""
    change = r"""
local function set(name, values) local service = game:GetService(name) :: any for key, value in values do service[key] = value end end
set("Lighting", { Ambient = Color3.new(), OutdoorAmbient = Color3.new(0.5, 0.5, 0.5), Brightness = 1, ClockTime = 14, GeographicLatitude = 0, FogEnd = 9000, FogColor = Color3.new(), GlobalShadows = true, ExposureCompensation = 0 })
set("SoundService", { AmbientReverb = Enum.ReverbType.NoReverb, DistanceFactor = 3, DopplerScale = 1, RolloffScale = 1, RespectFilteringEnabled = false })
set("StarterPlayer", { CameraMaxZoomDistance = 100, CharacterWalkSpeed = 10, CharacterMaxSlopeAngle = 60, CameraMode = Enum.CameraMode.Classic, EnableMouseLockOption = true, AutoJumpEnabled = true, DevComputerMovementMode = Enum.DevComputerMovementMode.UserChoice })
set("StarterGui", { ScreenOrientation = Enum.ScreenOrientation.LandscapeLeft })
set("Workspace", { Gravity = 100, FallenPartsDestroyHeight = -400, GlobalWind = Vector3.zero })
set("Players", { CharacterAutoLoads = true, RespawnTime = 7 })
set("TextChatService", { CreateDefaultCommands = true, CreateDefaultTextChannels = true })
"""
    _there_and_back(ctx, ["Teams"], r"""
local function set(name, values) local service = game:GetService(name) :: any for key, value in values do service[key] = value end end
set("Lighting", { Ambient = Color3.new(0.3, 0.7, 0.1), OutdoorAmbient = Color3.fromRGB(1, 2, 3), Brightness = 2.55, ClockTime = 6.25, GeographicLatitude = 12.5, FogEnd = 512, FogColor = Color3.new(0.3, 0.2, 0.1), GlobalShadows = false, ExposureCompensation = 0.45 })
set("SoundService", { AmbientReverb = Enum.ReverbType.Cave, DistanceFactor = 4.5, DopplerScale = 0.5, RolloffScale = 2, RespectFilteringEnabled = true })
set("StarterPlayer", { CameraMaxZoomDistance = 41, CharacterWalkSpeed = 21, CharacterMaxSlopeAngle = 55, CameraMode = Enum.CameraMode.LockFirstPerson, EnableMouseLockOption = false, AutoJumpEnabled = false, DevComputerMovementMode = Enum.DevComputerMovementMode.Scriptable })
set("StarterGui", { ScreenOrientation = Enum.ScreenOrientation.Portrait })
set("Workspace", { Gravity = 55.5, FallenPartsDestroyHeight = -321, GlobalWind = Vector3.new(1, 0, -2) })
set("Players", { CharacterAutoLoads = false, RespawnTime = 2.5 })
set("TextChatService", { CreateDefaultCommands = false, CreateDefaultTextChannels = false })
make("Team", kept(game:GetService("Teams")), { Name = "Reds", TeamColor = BrickColor.new("Bright red"), AutoAssignable = false })
""", change + "\ngame:GetService('Teams').Kept.Reds.AutoAssignable = true", clear=change, settings=("Lighting", "SoundService", "StarterPlayer", "StarterGui", "Workspace", "Players", "TextChatService"))


RIG = r"""
local rig = make("Model", kept(workspace), { Name = "Rig" })
local parts = {}
for index, name in { "Root", "Torso", "Arm", "Hand", "Held", "Free" } do
	parts[name] = make("Part", rig, { Name = name, Anchored = __ANCHORED__ and name == "Root", Size = Vector3.new(1, 2, 1), CFrame = CFrame.new(index * 5, 100, 0) * CFrame.Angles(0, index, 0) })
end
local function join(class, name, one, other)
	make(class, parts[one], { Name = name, Part0 = parts[one], C0 = parts[one].CFrame:ToObjectSpace(parts[other].CFrame), Part1 = parts[other] })
end
join("Motor6D", "Waist", "Root", "Torso")
join("Motor6D", "Shoulder", "Torso", "Arm")
join("Weld", "Grip", "Arm", "Hand")
make("WeldConstraint", parts.Root, { Name = "Holds", Part0 = parts.Root, Part1 = parts.Held })
"""

# What somebody does to a rig in Studio, which a push of the files as they were before takes back.
POSES = {
    "a motor turned": "rig.Root.Waist.C0 *= CFrame.Angles(0, 1, 0)",
    "two motors of one chain turned": "rig.Root.Waist.C0 *= CFrame.Angles(0, 1, 0) rig.Torso.Shoulder.C0 *= CFrame.new(0, 2, 0)",
    "the whole rig moved and a motor turned": "rig.Root.CFrame *= CFrame.new(0, 0, 9) rig.Torso.Shoulder.C0 *= CFrame.Angles(1, 0, 0)",
    "one part moved by its position": "rig.Torso.Position += Vector3.new(0, 7, 0)",
    "a weld that holds another part": "rig.Arm.Grip.Part1 = rig.Free",
    "a weld that holds another part elsewhere": "rig.Arm.Grip.C0 = CFrame.new(0, 4, 0) rig.Arm.Grip.Part1 = rig.Free",
    "a motor turned off and its part moved": "rig.Root.Waist.Enabled = false rig.Torso.CFrame *= CFrame.new(3, 0, 0)",
    "a constraint turned off and its part moved": "rig.Root.Holds.Enabled = false rig.Held.CFrame *= CFrame.new(3, 0, 0)",
    "a new weld that pulls a part over": "local weld = Instance.new('Weld') weld.Name, weld.Part0, weld.Part1, weld.C0 = 'New', rig.Root, rig.Free, CFrame.new(0, 3, 0) weld.Parent = rig.Root",
    "a weld gone and its part moved": "rig.Arm.Grip:Destroy() rig.Hand.CFrame *= CFrame.new(0, 0, 4)",
    "a motor turned and its part changed": "rig.Root.Waist.C0 *= CFrame.Angles(0, 1, 0) rig.Torso.CustomPhysicalProperties = PhysicalProperties.new(2, 0.5, 0.5) rig.Torso.PivotOffset = CFrame.new(0, 1, 0)",
    "a motor turned and a weld that holds another part": "rig.Root.Waist.C0 *= CFrame.Angles(0, 1, 0) rig.Arm.Grip.Part1 = rig.Free",
}


def a_rig_goes_back_to_its_pose(ctx: Context):
    """SYNC-416: whatever somebody does to the parts and the joints of a rig in Studio, a push of the files as they
    were before gives it back its pose, joints and places, and the files stay as they were; anchored or not."""
    ctx.open_studio()
    shown = SHOWN.replace("__CONTAINERS__", "workspace").replace("__SERVICES__", "").replace("__MORE__", "")
    gone = "local kept = workspace:FindFirstChild('Kept') if kept then kept:Destroy() end return true"
    store, held = ctx.root / WORKSPACE, ctx.root / ".first.renium"
    wrong = []
    try:
        for anchored in ("true", "false"):
            for pose, change in POSES.items():
                ctx.luau(gone)
                ctx.luau(MAKE + RIG.replace("__ANCHORED__", anchored) + "\nreturn true")
                ctx.rbx("pl", "--replace-local", timeout=180)
                first = ctx.luau(shown)
                shutil.copyfile(store, held)
                ctx.luau("local rig = workspace.Kept.Rig " + change + "\nreturn true")
                changed = _difference(first, ctx.luau(shown))
                pulled = ctx.rbx("pl", timeout=180)
                shutil.copyfile(held, store)
                pushed = ctx.rbx("ps", "--yes", timeout=240, ok=None)
                left = _difference(first, ctx.luau(shown))
                if pushed.ok:
                    ctx.rbx("pl", timeout=180)
                told = [
                    "the change changed nothing" * (changed == ""),
                    "the pull saw nothing" * (not pulled.get("changedPaths")),
                    pushed.error if not pushed.ok else "",
                    left,
                    _store_changes(ctx, held.name, WORKSPACE) if store.read_bytes() != held.read_bytes() else "",
                ]
                wrong += [f"{pose} ({'anchored' if anchored == 'true' else 'free'}): " + " | ".join(filter(None, told))] * any(told)
    finally:
        ctx.luau(gone)
    ctx.expect(not wrong, f"{len(wrong)} poses: " + "\n".join(wrong))


QUIET_FIRST = {
    "FloatCurve": "one:SetKeys({ FloatCurveKey.new(0, 1, linear), FloatCurveKey.new(1, 2, linear) })",
    "RotationCurve": "one:InsertKey(RotationCurveKey.new(0, CFrame.identity, linear))",
    "MarkerCurve": "one:InsertMarkerAtTime(0.25, 'hit')",
    "LocalizationTable": "one:SetEntries({ { Key = 'Hello', Source = 'Hello', Context = '', Example = '', Values = { de = 'Hallo' } } })",
    "HumanoidDescription": "one:SetEmotes({ Wave = { 507770239 } })",
    "AudioEmitter": "one:SetDistanceAttenuation({ [0] = 1, [80] = 0 })",
    "AudioListener": "one:SetAngleAttenuation({ [0] = 1, [90] = 0.25 })",
    "StyleRule": "one:SetProperty('BackgroundTransparency', 0.25)",
    "StyleQuery": "one:SetCondition('MinSize', Vector2.new(4, 4))",
    "Path2D": "one:SetControlPoints({ Path2DControlPoint.new(UDim2.fromOffset(1, 1)), Path2DControlPoint.new(UDim2.fromOffset(9, 1)) })",
    "HapticEffect": "one.Type = Enum.HapticEffectType.Custom one:SetWaveformKeys({ FloatCurveKey.new(0, 1, linear), FloatCurveKey.new(50, 0, linear) })",
}
QUIET_SECOND = {
    "FloatCurve": "one:InsertKey(FloatCurveKey.new(0.5, 9, Enum.KeyInterpolationMode.Constant))",
    "RotationCurve": "one:InsertKey(RotationCurveKey.new(1, CFrame.Angles(0, 2, 0), Enum.KeyInterpolationMode.Cubic))",
    "MarkerCurve": "one:InsertMarkerAtTime(0.75, 'miss')",
    "LocalizationTable": "one:SetEntryValue('Hello', 'Hello', '', 'de', 'Servus')",
    "HumanoidDescription": "one:SetEquippedEmotes({ 'Wave' })",
    "AudioEmitter": "one:SetDistanceAttenuation({ [0] = 1, [50] = 0 })",
    "AudioListener": "one:SetAngleAttenuation({ [0] = 1, [180] = 0.5 })",
    "StyleRule": "one:SetProperty('BackgroundTransparency', 0.5)",
    "StyleQuery": "one:SetCondition('MinSize', Vector2.new(8, 4))",
    "Path2D": "one:SetControlPoints({ Path2DControlPoint.new(UDim2.fromOffset(1, 1)), Path2DControlPoint.new(UDim2.fromOffset(5, 9)) })",
    "HapticEffect": "one:SetWaveformKeys({ FloatCurveKey.new(0, 1, linear), FloatCurveKey.new(100, 0, linear) })",
}
QUIET_SHOWN = """local held, kept = {}, game.ReplicatedStorage.Kept
for _, one in kept:GetChildren() do
	local copy = Instance.fromExisting(one)
	local bytes = game:GetService("SerializationService"):SerializeInstancesAsync({ copy })
	held[one.Name] = buffer.tostring(game:GetService("EncodingService"):Base64Encode(bytes))
end
for _, material in { "Plastic", "Grass" } do held[material] = game.MaterialService:GetBaseMaterialOverride(Enum.Material[material]) end
return held"""


def what_studio_tells_nobody_goes_both_ways(ctx: Context):
    """SYNC-417: keys of curves, translations, emotes, attenuations, styles, haptics and materials, which Studio
    changes with no event: each comes with the next pull, alone, and a push of the files before it puts it back;
    one that changes with Live Sync on comes by itself."""
    ctx.open_studio()
    linear = "local linear = Enum.KeyInterpolationMode.Linear "
    stores = ["instances/ReplicatedStorage.renium", "instances/MaterialService.renium"]
    wrong = []

    def change(one: str, code: str):
        ctx.luau(f"{linear}local one = game.ReplicatedStorage.Kept.{one} {code} return true")

    def held() -> dict:
        return {store: (ctx.root / store).read_bytes() if (ctx.root / store).exists() else b"" for store in stores}

    try:
        ctx.luau(
            "local kept = Instance.new('Folder') kept.Name = 'Kept' kept.Parent = game.ReplicatedStorage "
            f"for _, class in {{ {', '.join(map(repr, QUIET_FIRST))} }} do local one = Instance.new(class) one.Name = class one.Parent = kept end "
            "for _, name in { 'Mine', 'Other' } do local variant = Instance.new('MaterialVariant') variant.Name = name variant.Parent = game.MaterialService end "
            "game.MaterialService:SetBaseMaterialOverride(Enum.Material.Plastic, 'Mine') return true"
        )
        for one, code in QUIET_FIRST.items():
            change(one, code)
        ctx.rbx("pl", timeout=180)
        _pull_finds_nothing(ctx, "a second pull")
        first, files = ctx.luau(QUIET_SHOWN), held()
        for one, code in QUIET_SECOND.items():
            change(one, code)
            second = ctx.luau(QUIET_SHOWN)
            changed = [name for name in first if first[name] != second[name]]
            pulled = ctx.rbx("pl", timeout=180)
            paths = [Path(path).name for path in pulled.get("changedPaths") or []]
            (ctx.root / stores[0]).write_bytes(files[stores[0]])
            pushed = ctx.rbx("ps", "--yes", timeout=240, ok=None)
            after = ctx.luau(QUIET_SHOWN)
            left = [name for name in first if first[name] != after[name]]
            (ctx.root / ".pushed.renium").write_bytes((ctx.root / stores[0]).read_bytes())
            again = ctx.rbx("pl", timeout=180).get("changedPaths")
            told = [
                f"the change reached {changed}" * (changed != [one]),
                f"the pull brought {paths}" * (paths != ["ReplicatedStorage.renium"]),
                pushed.error if not pushed.ok else "",
                f"the push left {left}" * bool(left),
                f"a later pull found news: {again} {_store_changes(ctx, '.pushed.renium', stores[0])}" if again else "",
            ]
            wrong += [f"{one}: " + " | ".join(filter(None, told))] * any(told)
        ctx.luau("game.MaterialService:SetBaseMaterialOverride(Enum.Material.Plastic, 'Other') game.MaterialService:SetBaseMaterialOverride(Enum.Material.Grass, 'Mine') return true")
        pulled = ctx.rbx("pl", timeout=180)
        paths = [Path(path).name for path in pulled.get("changedPaths") or []]
        (ctx.root / stores[1]).write_bytes(files[stores[1]])
        pushed = ctx.rbx("ps", "--yes", timeout=240, ok=None)
        after = ctx.luau(QUIET_SHOWN)
        if paths != ["MaterialService.renium"] or not pushed.ok or after != first:
            wrong.append(f"materials: the pull brought {paths}, the push {pushed.error}, then {after['Plastic']} and {after['Grass']}")
        ctx.rbx("lon", timeout=120)
        before = held()
        change("FloatCurve", QUIET_SECOND["FloatCurve"])
        deadline = time.monotonic() + 20
        while held()[stores[0]] == before[stores[0]] and time.monotonic() < deadline:
            time.sleep(0.2)
        wrong += ["Live Sync never brought the keys of a curve"] * (held()[stores[0]] == before[stores[0]])
        ctx.rbx("lof", ok=None, timeout=60)
    finally:
        ctx.rbx("lof", ok=None, timeout=60)
        ctx.luau(
            "local kept = game.ReplicatedStorage:FindFirstChild('Kept') if kept then kept:Destroy() end "
            "for _, name in { 'Mine', 'Other' } do local one = game.MaterialService:FindFirstChild(name) if one then one:Destroy() end end "
            "for _, material in { Enum.Material.Plastic, Enum.Material.Grass } do game.MaterialService:SetBaseMaterialOverride(material, '') end return true"
        )
    ctx.expect(not wrong, "\n".join(wrong))


def the_plugin_alone_goes_both_ways(ctx: Context):
    """SYNC-420: where the native helper cannot work in a Studio, as on the day Studio updates, a pull, a push and Live
    Sync still bring what scripts can read and set, through the plugin alone, and what it cannot read stays in the files:
    the keys of a curve and emotes. The program stands in a folder without the helper here."""
    if sys.platform != "linux":
        raise ScenarioSkip("only on Linux is the helper a file of its own that can be left out")
    runner = sys.modules[type(ctx).__module__]
    whole = runner.RBX
    package = Path(shutil.which(whole)).resolve().parent
    alone = ctx.root / ".alone" / "rbx"
    shutil.copytree(package, alone.parent, ignore=shutil.ignore_patterns("renium.exe"))
    ctx.open_studio()
    made = [f"do local one = Instance.new('{one}') one.Name = '{one}' {QUIET_FIRST[one]} one.Parent = game.ReplicatedStorage end" for one in ("FloatCurve", "HumanoidDescription")]
    ctx.luau("local linear = Enum.KeyInterpolationMode.Linear " + " ".join(made) + " return true")
    ctx.rbx("pl", timeout=180)
    first = (ctx.root / STORAGE).read_bytes()
    ctx.luau("game.ReplicatedStorage.FloatCurve:InsertKey(FloatCurveKey.new(3, 1, Enum.KeyInterpolationMode.Linear)) game.ReplicatedStorage.HumanoidDescription:SetEmotes({ Wave = { 507770453 } }) return true")
    ctx.rbx("pl", timeout=180)
    shutil.copyfile(ctx.root / STORAGE, ctx.root / ".read.renium")
    (ctx.root / STORAGE).write_bytes(first)

    def stored() -> list:
        told = ctx.rbx("cmp", ".read.renium", STORAGE, "--full", ok=None)
        return [told.get(key) for key in ("added", "removed", "changed")]

    ctx.close_studio()
    runner.RBX, os.environ["RENIUM_DAEMON_NAME"] = str(alone), os.environ.get("RENIUM_DAEMON_NAME", "rows") + "-alone"
    try:
        ctx.open_studio()
        studio = next(client for client in ctx.rbx("status", timeout=60).get("clients") if client.get("role") == "edit")
        probed = ctx.rbx("native-probe", "--pid", str(studio["pid"]), ok=None)
        ctx.expect_in("is missing", probed.stdout + probed.stderr, "the helper cannot work here")
        for want in ("2 keys, emote 507770239", "3 keys, emote 507770453"):
            ctx.rbx("ps", "--yes", timeout=240)
            held = ctx.luau(
                "local storage = game.ReplicatedStorage "
                "return #storage.FloatCurve:GetKeys() .. ' keys, emote ' .. tostring((storage.HumanoidDescription:GetEmotes().Wave or {})[1])"
            )
            ctx.expect(held == want, f"a push of the plugin alone left {held}, not {want}")
            shutil.copyfile(ctx.root / ".read.renium", ctx.root / STORAGE)
        ctx.luau("local one = Instance.new('IntValue') one.Name = 'Beside' one.Parent = game.ReplicatedStorage return true")
        ctx.rbx("pl", timeout=180)
        ctx.expect(stored() == [1, 0, 0], "a pull of the plugin alone: " + _store_changes(ctx, ".read.renium", STORAGE))
        _there_and_back(ctx, ["Workspace", "ServerScriptService"], r"""
local model = make("Model", kept(workspace), {})
local base = make("Part", model, { Name = "Base", Anchored = true, CFrame = CFrame.new(1, 20, 3) * CFrame.Angles(0.5, 1, 0), Size = Vector3.new(4, 1.5, 2), Color = Color3.fromRGB(12, 200, 90), Material = Enum.Material.Slate })
make("Part", model, { Name = "Twin", Anchored = true, CFrame = CFrame.new(9, 20, 3) })
make("Part", model, { Name = "Twin", Anchored = true, CFrame = CFrame.new(9, 30, 3) })
model.PrimaryPart = base
make("ObjectValue", model, { Name = "Points", Value = base })
make("StringValue", model, { Name = "Text", Value = "ein \"Wort\"\n\tüber zwei Zeilen" })
local emitter = make("ParticleEmitter", base, { Rate = 3, Color = ColorSequence.new(Color3.new(1, 0, 0), Color3.new(0, 0, 1)), Size = NumberSequence.new(1, 4) })
emitter:SetAttribute("Level", 7)
emitter:SetAttribute("Place", Vector3.new(1, 2, 3))
make("PointLight", base, { Range = 12, Brightness = 2.5, Shadows = true }) -- the last child, as a push makes it anew
base:AddTag("Shop")
local scripts = kept(game.ServerScriptService)
make("Script", scripts, { Name = "Run", Source = 'print("one")\n' })
make("ModuleScript", make("ModuleScript", scripts, { Name = "Outer", Source = "return script.Inner" }), { Name = "Inner", Source = "return 1" })
""", r"""
local model, scripts = workspace.Kept.Model, game.ServerScriptService.Kept
model.Base.Color, model.Base.Size, model.Base.Material = Color3.fromRGB(200, 12, 90), Vector3.new(1, 1, 1), Enum.Material.Plastic
model.Base.PointLight:Destroy()
model.Points.Value = model.Twin
model.Text.Value = ""
model.Base.ParticleEmitter:SetAttribute("Level", nil)
model.Base.ParticleEmitter.Size = NumberSequence.new(2)
model.Base:RemoveTag("Shop")
model.Base:AddTag("Sale")
Instance.new("Folder", model).Name = "New"
scripts.Run.Source, scripts.Outer.Inner.Source = 'print("two")', "return 2"
""")
        ctx.luau("local one = Instance.new('IntValue') one.Name = 'Live' one.Parent = workspace return true")
        ctx.rbx("pl", timeout=180)
        ctx.rbx("lon", timeout=120)
        ctx.write("src/ServerScriptService/Live.server.luau", "print('live')\n")
        _waited(ctx, lambda: ctx.luau("local one = game.ServerScriptService:FindFirstChild('Live') return one and one.Source") == "print('live')\n", "a file written with Live Sync on did not reach Studio")
        ctx.luau("workspace.Live.Value = 41 return true")
        _waited(ctx, lambda: ctx.rbx("bg", "-f", WORKSPACE, "Live", "Value", ok=None).json == 41, "a value changed in Studio with Live Sync on did not reach the files")
        ctx.luau("game.ReplicatedStorage.Beside:Destroy() return true")
        _waited(ctx, lambda: stored() != [1, 0, 0], "an instance that went with Live Sync on stayed in the files")
        ctx.expect(stored() == [0, 0, 0], "Live Sync of the plugin alone: " + _store_changes(ctx, ".read.renium", STORAGE))
    finally:
        ctx.rbx("lof", ok=None)
        ctx.close_studio()
        ctx.rbx("dm", "stop", ok=None)
        runner.RBX = whole


SCENARIOS = [
    Scenario("SYNC-410", "values of every type go both ways", "small", values_of_every_type),
    Scenario("SYNC-411", "interfaces go both ways", "small", interfaces_go_both_ways),
    Scenario("SYNC-412", "models and joints go both ways", "small", models_and_joints_go_both_ways),
    Scenario("SYNC-413", "ground, materials and collision groups go both ways", "small", ground_materials_and_collision_groups_go_both_ways),
    Scenario("SYNC-414", "animations, translations and script flags go both ways", "small", what_only_its_own_functions_read_goes_both_ways),
    Scenario("SYNC-415", "settings of services go both ways", "small", settings_of_services_go_both_ways),
    Scenario("SYNC-416", "a rig goes back to its pose", "small", a_rig_goes_back_to_its_pose),
    Scenario("SYNC-417", "what Studio tells nobody goes both ways", "small", what_studio_tells_nobody_goes_both_ways),
    Scenario("SYNC-420", "the plugin alone goes both ways", "small", the_plugin_alone_goes_both_ways),
]
