-- What one script prints in Studio's Edit window and in `rbx test --offline`. PLAY-154 compares the two, line by line.
local HttpService = game:GetService("HttpService")
local TweenService = game:GetService("TweenService")

local function show(name, ...)
	local parts = {}
	for index = 1, select("#", ...) do
		parts[index] = tostring((select(index, ...)))
	end
	print(name .. " = " .. table.concat(parts, " | "))
end

local function near(value)
	if typeof(value) == "Vector3" then
		return `{near(value.X)} {near(value.Y)} {near(value.Z)}`
	end
	return string.format("%.3f", if math.abs(value) < 0.0005 then 0 else value)
end

local function failure(name, run, ...)
	local worked, message = pcall(run, ...)
	show(name, worked, (tostring(message):gsub("^.-:%d+: ", ""):gsub("0x%x+", "0x")))
end

-- Seeded numbers
local random = Random.new(42)
show("Random", random:NextInteger(1, 1000), random:NextNumber(), random:NextNumber(-5, 5), random:NextInteger(-3, 3))
show("NextUnitVector", random:NextUnitVector())
local list = { 1, 2, 3, 4, 5, 6, 7, 8, 9 }
random:Shuffle(list)
show("Shuffle", table.concat(list, ","))
local twin = random:Clone()
show("Clone", twin:NextInteger(1, 1e6) == random:NextInteger(1, 1e6), Random.new(0):NextInteger(1, 100), Random.new(-7.9):NextInteger(1, 100), Random.new(2 ^ 40):NextInteger(1, 100))
local function bits(value)
	return (string.pack(">f", value):gsub(".", function(byte)
		return string.format("%02x", byte:byte())
	end))
end
local drawn = Random.new(11)
for name, draw in
	{
		function()
			local unit = drawn:NextUnitVector()
			return string.format("%.6f,%.6f,", unit.X, unit.Y) .. bits(unit.Z)
		end,
		function()
			return tostring(drawn:NextNumber(-3, 1e3))
		end,
		function()
			return tostring(drawn:NextInteger(-2 ^ 40, 2 ^ 50))
		end,
		function()
			return tostring(math.random(-5, 1e9))
		end,
	}
do
	local parts = {}
	for index = 1, 40 do
		math.randomseed(index * name)
		parts[index] = draw()
	end
	show("drawn " .. name, table.concat(parts, " "))
end
math.randomseed(7)
show("math.random", math.random(), math.random(10), math.random(5, 9), math.random(1, 2 ^ 31 - 1))
show("noise", math.noise(0.3, 1.7, 2.9), math.noise(5.5), math.noise(-100.25, 3.5), math.noise(1, 2, 3))

-- JSON
local function json(name, value)
	failure("JSONEncode " .. name, HttpService.JSONEncode, HttpService, value)
end
json("list", { 1, 2.5, 'a"b/\n\u{e9}\t\\', true, 0.1, 1 / 3, -0.5, 1e21, 1e-7, 123456789012 })
json("empty", {})
json("text", "plain")
json("number", 5)
json("one key", { name = "x" })
json("keys", { b = 1, a = 2, c = { 3 }, long = { deep = { er = true } }, z = "z", y = false })
json("number keys", { [2] = "b", [1] = "a" })
json("gap", { 1, nil, 3 })
json("mixed", { 1, 2, x = 3 })
json("vector", { at = Vector3.new(1, 2, 3) })
json("nan", { 0 / 0, math.huge, -math.huge })
local decoded = HttpService:JSONDecode('{"a":[1,2.5,{"b":null}],"c":"\\u00e9\\n","d":1e3,"e":true}')
show("JSONDecode", decoded.a[2], decoded.a[3].b, decoded.c, decoded.d, decoded.e)
failure("JSONDecode broken", HttpService.JSONDecode, HttpService, "{broken")
local letters = {}
for byte = 32, 126 do
	letters[#letters + 1] = string.char(byte)
end
show("UrlEncode", HttpService:UrlEncode(table.concat(letters) .. "\u{e9}\n\t\0\127"))

-- Maths and values
local frame = CFrame.fromOrientation(0.4, -1.1, 2.3) + Vector3.new(1, 2, 3)
local other = CFrame.Angles(0.3, 0.5, -0.7) * CFrame.new(4, -5, 6)
for _, value in { { "CFrame", frame }, { "product", frame * other }, { "inverse", frame:Inverse() }, { "to object", frame:ToObjectSpace(other) }, { "lerp", frame:Lerp(other, 0.3) }, { "lookAt", CFrame.lookAt(Vector3.new(1, 2, 3), Vector3.new(-4, 9, 2)) } } do
	local parts = { value[2]:GetComponents() }
	for index, part in parts do
		parts[index] = near(part)
	end
	show(value[1], table.concat(parts, " "))
end
for _, order in Enum.RotationOrder:GetEnumItems() do
	local x, y, z = other:ToEulerAngles(order)
	show("Euler " .. order.Name, near(x), near(y), near(z))
end
local axis, angle = frame:ToAxisAngle()
show("ToAxisAngle", near(axis), near(angle))
show("Vector3", Vector3.new(1, 2, 3):Cross(Vector3.new(-2, 0.5, 4)), Vector3.new(3, 4, 0).Magnitude, Vector3.new(1, 2, 3):Dot(Vector3.new(4, 5, 6)), Vector3.new(1, -2, 3):Max(Vector3.zero), Vector3.new(7, 8, 9) // 2, -Vector3.one)
show("Vector3 angle", near(Vector3.new(1, 0, 0):Angle(Vector3.new(0, 1, 1))), near(Vector3.new(1, 0, 0):Angle(Vector3.new(0, 1, 1), Vector3.new(0, -1, 0))))
show("Vector2", Vector2.new(3, 4).Unit, Vector2.new(1, 2):Lerp(Vector2.new(5, 6), 0.25), Vector2.new(1.5, -2) * 2)
show("UDim2", UDim2.new(0.5, 10, 1, -5) + UDim2.fromScale(0.25, 0.5), UDim2.fromOffset(3, 4):Lerp(UDim2.fromScale(1, 1), 0.5))
show("Color3", Color3.fromRGB(12, 200, 90), Color3.fromRGB(12, 200, 90):ToHex(), Color3.fromHSV(0.3, 0.5, 0.8), Color3.fromHex("#ff8800"), Color3.new(1, 0, 0):Lerp(Color3.new(0, 0, 1), 0.25))
show("ToHSV", Color3.fromRGB(12, 200, 90):ToHSV())
show("BrickColor", BrickColor.new("Bright red"), BrickColor.new("Bright red").Number, BrickColor.new("Bright red").Color, BrickColor.new(Color3.new(0, 0.9, 0.1)), BrickColor.new("No such color"))
show("sequences", NumberSequence.new(0, 1), ColorSequence.new(Color3.new(1, 0, 0), Color3.new(0, 1, 0)), NumberRange.new(2, 5))
show("Rect", Rect.new(1, 2, 11, 22), Rect.new(1, 2, 11, 22).Width, Region3.new(Vector3.zero, Vector3.new(4, 8, 12)).Size)
show("Ray", Ray.new(Vector3.zero, Vector3.new(0, 0, 2)).Unit, Ray.new(Vector3.zero, Vector3.xAxis):ClosestPoint(Vector3.new(5, 3, 0)))
show("Font", Font.new("rbxasset://fonts/families/Arial.json", Enum.FontWeight.Bold), Font.fromEnum(Enum.Font.Gotham).Family)
show("DateTime", DateTime.fromUnixTimestamp(1e9):ToIsoDate(), DateTime.fromIsoDate("2026-12-24T18:30:00Z").UnixTimestamp, os.date("!%Y-%m-%d %H:%M:%S", 0))
for _, value in {
	{ "less", frame - Vector3.new(3, 2, 1) },
	{ "lookAlong", CFrame.lookAlong(Vector3.new(1, 2, 3), Vector3.new(-4, 9, 2), Vector3.xAxis) },
	{ "fromMatrix", CFrame.fromMatrix(Vector3.new(1, 2, 3), Vector3.zAxis, Vector3.yAxis) },
	{ "fromAxisAngle", CFrame.fromAxisAngle(Vector3.new(1, 2, 2), 0.8) },
	{ "twelve numbers", CFrame.new(1, 2, 3, 0, 0, 1, 0, 1, 0, -1, 0, 0) },
	{ "a turn of four", CFrame.new(1, 2, 3, 0.5, 0.5, 0.5, 0.5) },
	{ "Rotation", frame.Rotation },
	{ "Orthonormalize", frame:Orthonormalize() },
} do
	local parts = { value[2]:GetComponents() }
	for index, part in parts do
		parts[index] = near(part)
	end
	show(value[1], table.concat(parts, " "))
end
show("of a CFrame", near(frame * Vector3.new(4, 5, 6)), near(frame:PointToObjectSpace(Vector3.new(4, 5, 6))), near(frame:VectorToWorldSpace(Vector3.new(4, 5, 6))), near(frame.LookVector), near(frame.RightVector), near(frame.UpVector), near(frame.XVector), near(frame.Position), frame == frame + Vector3.zero)
show("sums of Vector3", Vector3.new(1, 2, 3) + Vector3.new(4, 5, 6), Vector3.new(1, 2, 3) - Vector3.new(4, 5, 7), Vector3.new(1, 2, 3) * Vector3.new(4, 5, 6), Vector3.new(6, 8, 10) / 4, 2 / Vector3.new(1, 2, 4), Vector3.new(1, 2, 3):FuzzyEq(Vector3.new(1, 2, 3.000001)), Vector3.new(-1.5, 2.5, 0):Floor(), Vector3.new(-1.5, 2.5, 0):Sign(), Vector3.new(-1.5, 2.5, 0):Abs(), Vector3.new(1, 5, 3):Min(Vector3.new(2, 2, 2)))
show("sums of Vector2", Vector2.new(1, 2) + Vector2.new(0.5, -3), Vector2.new(1, 2) - Vector2.new(0.5, -3), Vector2.new(7, 8) / 2, Vector2.new(7, 8) // Vector2.new(2, 3), -Vector2.one, 3 * Vector2.new(1, 2), Vector2.new(1, 2) == Vector2.new(1, 2), Vector2.new(1, 2):Dot(Vector2.new(3, 4)), Vector2.new(1, 2):Cross(Vector2.new(3, 4)), near(Vector2.new(1, 0):Angle(Vector2.new(0, 1))))
show("UDim", UDim.new(0.5, 10.7) + UDim.new(0.25, 3), UDim.new(0.5, 10) - UDim.new(0.25, 3), -UDim.new(0.5, 10), UDim.new(1, 2) == UDim.new(1, 2), UDim.new(1, 2).Offset)
show("parts of UDim2", UDim2.new(UDim.new(0.5, 10), UDim.new(1, -5)) - UDim2.fromScale(0.25, 0.5), UDim2.new(0.1, 2, 0.3, 4).Y, UDim2.new(0.1, 2, 0.3, 4).Width, UDim2.new(UDim.new(1, 2)), UDim2.fromOffset(3.9, -3.9), UDim2.new() == UDim2.fromScale(0, 0))
failure("Vector2 times text", function()
	return Vector2.one * ("x" :: any)
end)
failure("UDim2 times", function()
	return UDim2.new() * (2 :: any)
end)
failure("CFrame plus a number", function()
	return CFrame.identity + (2 :: any)
end)
failure("CFrame is fixed", function()
	(CFrame.identity :: any).Position = Vector3.one
end)
failure("Color3 member", function()
	return (Color3.new() :: any).Red
end)
failure("order of Vector2", function()
	return (Vector2.one :: any) < Vector2.zero
end)
show("typeof", typeof(frame), typeof(Enum.Material), typeof(Enum.Material.Grass), typeof(workspace), typeof(random), type(Vector3.zero), typeof(workspace.Changed))
show("Enum", Enum.Material.Grass, Enum.Material.Grass.Value, Enum.Material.Grass.Name, #Enum.Axis:GetEnumItems(), Enum.KeyCode.E.Value, Enum.Material:FromValue(1280), Enum.Material:FromName("Nope"))
show("format", string.format("%5.2f|%-5d|%05d|%x|%q|%s|%g", 3.14159, 42, 42, 255, "a\nb", "s", 1e20), tostring(1e15), tostring(1e16), tostring(0.1 + 0.2), tostring(-0))
for _, style in Enum.EasingStyle:GetEnumItems() do
	local parts = {}
	for _, direction in Enum.EasingDirection:GetEnumItems() do
		for _, at in { 0, 0.1, 0.37, 0.5, 0.8, 1 } do
			local ok, value = pcall(TweenService.GetValue, TweenService, at, style, direction)
			table.insert(parts, if ok then near(value) else tostring(value))
		end
	end
	show("ease " .. style.Name, table.concat(parts, " "))
end

-- To the last digit, from numbers drawn anew for each line
local function flat()
	return Vector2.new(drawn:NextNumber(-9, 9), drawn:NextNumber(-9, 9))
end
local function solid()
	return Vector3.new(drawn:NextNumber(-9, 9), drawn:NextNumber(-9, 9), drawn:NextNumber(-9, 9))
end
local function said(value)
	local kind = typeof(value)
	if kind == "Color3" then
		return `{value.R},{value.G},{value.B},{value:ToHex()}`
	elseif kind == "UDim2" then
		return `{value.X.Scale},{value.X.Offset},{value.Y.Scale},{value.Y.Offset}`
	elseif kind == "Vector2" then
		return `{value.X},{value.Y}`
	elseif kind == "Vector3" then
		return `{value.X},{value.Y},{value.Z}`
	end
	return tostring(value)
end
local function share()
	return drawn:NextNumber()
end
local function color()
	return Color3.fromRGB(drawn:NextInteger(0, 255), drawn:NextInteger(0, 255), drawn:NextInteger(0, 255))
end
local function offsets()
	return UDim2.new(share(), drawn:NextNumber(-90, 90), share(), drawn:NextNumber(-90, 90))
end
for _, line in
	{
		{ "ToHSV", function() return table.concat({ color():ToHSV() }, ",") end },
		{ "fromHSV", function() return Color3.fromHSV(share(), share(), share()) end },
		{ "Color3 Lerp", function() return color():Lerp(color(), share()) end },
		{ "noise", function() return math.noise(drawn:NextNumber(-9, 9), drawn:NextNumber(-9, 9), drawn:NextNumber(-9, 9)) end },
		{ "Vector2 Magnitude", function() return flat().Magnitude end },
		{ "Vector2 Unit", function() return flat().Unit end },
		{ "Vector2 Dot", function() return flat():Dot(flat()) end },
		{ "Vector2 Cross", function() return flat():Cross(flat()) end },
		{ "Vector2 Lerp", function() return flat():Lerp(flat(), share()) end },
		{ "Vector2 by a number", function() return flat() * drawn:NextNumber(1, 9) end },
		{ "Vector2 over a number", function() return flat() / drawn:NextNumber(1, 9) end },
		{ "a number over Vector2", function() return drawn:NextNumber(1, 9) / flat() end },
		{ "Vector2 over Vector2", function() return flat() / flat() end },
		{ "Vector2 whole", function() return flat() // flat() end },
		{ "Vector3 Unit", function() return solid().Unit end },
		{ "Vector3 Dot", function() return solid():Dot(solid()) end },
		{ "Vector3 Cross", function() return solid():Cross(solid()) end },
		{ "Vector3 Lerp", function() return solid():Lerp(solid(), share()) end },
		{ "Vector3 over a number", function() return solid() / drawn:NextNumber(1, 9) end },
		{ "UDim2 Lerp", function() return offsets():Lerp(offsets(), share()) end },
		{ "BrickColor", function() return BrickColor.new(color()).Number end },
	} :: { { any } }
do
	local parts = {}
	for at = 1, 24 do
		parts[at] = said(line[2]())
	end
	show(line[1] .. " of many", table.concat(parts, " "))
end

-- Instances: what a new one has, names, children and attributes
for _, properties in {
	{ "Part", "Size Position Anchored CanCollide CanTouch CanQuery Transparency Material BrickColor Shape CastShadow TopSurface Massless Name" },
	{ "MeshPart", "Size MeshId CollisionFidelity DoubleSided" },
	{ "Model", "Name PrimaryPart LevelOfDetail" },
	{ "TextLabel", "Text TextSize Size Position BackgroundTransparency BackgroundColor3 BorderSizePixel TextColor3 RichText TextWrapped ZIndex Visible AutomaticSize FontFace" },
	{ "TextButton", "AutoButtonColor Modal Active Text" },
	{ "ScreenGui", "Enabled ResetOnSpawn DisplayOrder IgnoreGuiInset ZIndexBehavior" },
	{ "PointLight", "Brightness Range Color Shadows Enabled" },
	{ "Sound", "Volume Looped PlaybackSpeed RollOffMaxDistance SoundId IsPlaying" },
	{ "ParticleEmitter", "Rate Lifetime Speed Size Color LightEmission Enabled" },
	{ "ProximityPrompt", "ActionText ObjectText HoldDuration KeyboardKeyCode MaxActivationDistance RequiresLineOfSight" },
	{ "Humanoid", "Health MaxHealth WalkSpeed JumpPower JumpHeight UseJumpPower HipHeight DisplayName" },
	{ "Tool", "CanBeDropped RequiresHandle Grip Enabled ToolTip" },
	{ "WeldConstraint", "Enabled Part0" },
	{ "IntValue", "Value" },
	{ "UIListLayout", "Padding FillDirection SortOrder HorizontalAlignment Wraps" },
} do
	local made, parts = Instance.new(properties[1]), {}
	for name in properties[2]:gmatch("%S+") do
		local value = made[name]
		table.insert(parts, name .. " " .. tostring(value))
	end
	show("new " .. properties[1], table.concat(parts, ", "))
end
local tree = Instance.new("Folder")
tree.Name = "SameValues"
for _, name in { "B", "A", "B" } do
	local child = Instance.new("Part")
	child.Name = name
	child.Parent = tree
	Instance.new("Decal", child).Name = name .. "Decal"
end
local function names(things)
	local told = {}
	for index, thing in things do
		told[index] = thing.Name
	end
	return table.concat(told, " ")
end
show("children", names(tree:GetChildren()), names(tree:GetDescendants()), tree:FindFirstChild("B") == tree:GetChildren()[1], tree:FindFirstChild("ADecal"), tree:FindFirstChild("ADecal", true), tree:FindFirstChildWhichIsA("BasePart"), tree:FindFirstChildOfClass("BasePart"))
show("full name", tree.A.ADecal:GetFullName(), tree.A:IsDescendantOf(tree), tree:IsAncestorOf(tree), tree.A.ADecal:FindFirstAncestorWhichIsA("Part"))
show("query", names(tree:QueryDescendants("Part")), names(tree:QueryDescendants("#ADecal")))
tree:SetAttribute("Coins", 5)
tree:SetAttribute("At", Vector3.new(1, 2, 3))
failure("attribute name", tree.SetAttribute, tree, "no spaces!", 1)
failure("attribute value", tree.SetAttribute, tree, "Table", {})
local copy = tree:Clone()
show("clone", copy.Parent, copy:GetAttribute("Coins"), copy:GetAttribute("At"), names(copy:GetDescendants()), copy.A ~= tree.A)

-- The order of events
local heard = {}
local function hears(signal, name)
	signal:Connect(function(thing)
		table.insert(heard, name .. (if typeof(thing) == "Instance" then " " .. thing.Name else ""))
	end)
end
local watched = Instance.new("Folder")
watched.Name = "Watched"
watched.Parent = tree
hears(tree.ChildAdded, "ChildAdded")
hears(tree.DescendantAdded, "DescendantAdded")
hears(tree.ChildRemoved, "ChildRemoved")
hears(tree.DescendantRemoving, "DescendantRemoving")
hears(watched.AncestryChanged, "AncestryChanged")
hears(watched:GetPropertyChangedSignal("Name"), "Name changed")
hears(watched.AttributeChanged, "AttributeChanged")
hears(watched:GetAttributeChangedSignal("N"), "N changed")
hears(watched.Destroying, "Destroying")
copy.Parent = tree
watched.Name = "Renamed"
watched.Name = "Renamed"
watched:SetAttribute("N", 1)
watched:SetAttribute("N", 1)
watched:SetAttribute("N", nil)
task.defer(table.insert, heard, "deferred")
task.spawn(table.insert, heard, "spawned")
task.delay(0, table.insert, heard, "delayed")
copy.Parent = nil
watched:Destroy()
table.insert(heard, "end")
task.wait(0.1)
show("events", table.concat(heard, ", "))
failure("parent locked", function()
	watched.Parent = tree
end)

-- Errors
failure("no class", Instance.new, "NoSuchClass")
failure("abstract class", Instance.new, "BasePart")
failure("no member", function()
	return tree.A.NoSuchMember
end)
failure("no member to set", function()
	tree.A.NoSuchMember = 1
end)
failure("wrong type", function()
	tree.A.Size = 5
end)
failure("read only", function()
	tree.A.ClassName = "Part"
end)
failure("vector member", function()
	return (Vector3.zero :: any).Foo
end)
failure("vector is fixed", function()
	(Vector3.zero :: any).X = 1
end)
failure("enum", function()
	return Enum.Material.NoSuchMaterial
end)
failure("no service", game.GetService, game, "NoSuchService")
failure("own parent", function()
	tree.Parent = tree
end)
failure("into its child", function()
	tree.Parent = tree.A
end)
failure("arithmetic", function()
	return (Vector3.zero :: any) + 1
end)
failure("argument", CFrame.new, "x")
failure("missing argument", tree.FindFirstChild, tree)
failure("error with a table", function()
	error({})
end)

-- Rays and boxes against parts
local course = Instance.new("Folder")
course.Name = "SameValuesCourse"
local function part(class, shape, at, size, turned)
	local made = Instance.new(class)
	if shape then
		made.Shape = shape
	end
	made.Name = if shape then shape.Name else class
	made.Anchored = true
	made.Size = size
	made.CFrame = CFrame.new(at) * (turned or CFrame.identity)
	made.Parent = course
	return made
end
local far = Vector3.new(3000, 3000, 3000)
local shapes = {
	part("Part", Enum.PartType.Block, far, Vector3.new(4, 6, 8), CFrame.Angles(0.3, 0.7, 0)),
	part("Part", Enum.PartType.Ball, far + Vector3.new(40, 0, 0), Vector3.new(6, 6, 6)),
	part("Part", Enum.PartType.Cylinder, far + Vector3.new(80, 0, 0), Vector3.new(8, 5, 5), CFrame.Angles(0, 0, 0.5)),
	part("WedgePart", nil, far + Vector3.new(120, 0, 0), Vector3.new(4, 6, 8)),
	part("CornerWedgePart", nil, far + Vector3.new(160, 0, 0), Vector3.new(4, 6, 8)),
}
course.Parent = workspace
for _, shape in shapes do
	local parts = {}
	for _, from in { Vector3.new(0, 20, 0), Vector3.new(20, 0.7, 0.4), Vector3.new(-9, 9, 11), Vector3.new(1.1, -20, 1.3) } do
		local hit = workspace:Raycast(shape.Position + from, -from * 2)
		table.insert(parts, if hit then `{hit.Instance.Name} {near(hit.Distance)} {near(hit.Position - far)} normal {near(hit.Normal)} {hit.Material.Name}` else "nothing")
	end
	show("rays at " .. shape.Name, table.concat(parts, "; "))
end
local sphere = workspace:Spherecast(far + Vector3.new(0, 20, 0), 2, Vector3.new(0, -40, 0))
show("Spherecast", near(sphere.Distance), near(sphere.Position - far), near(sphere.Normal))
local block = workspace:Blockcast(CFrame.new(far + Vector3.new(40, 20, 0)), Vector3.new(2, 2, 2), Vector3.new(0, -40, 0))
show("Blockcast", near(block.Distance), near(block.Normal))
local params = OverlapParams.new()
params.FilterDescendantsInstances = { course }
params.FilterType = Enum.RaycastFilterType.Include
local function found(things)
	local told = {}
	for index, thing in things do
		told[index] = thing.Name
	end
	table.sort(told)
	return table.concat(told, " ")
end
show("boxes", found(workspace:GetPartBoundsInBox(CFrame.new(far + Vector3.new(20, 0, 0)), Vector3.new(50, 4, 4), params)), found(workspace:GetPartBoundsInRadius(far + Vector3.new(60, 0, 0), 18, params)))
local rayParams = RaycastParams.new()
rayParams.FilterDescendantsInstances = { shapes[1] }
show("filtered", workspace:Raycast(far + Vector3.new(0, 20, 0), Vector3.new(0, -40, 0), rayParams))
course:Destroy()
-- What each kind of collision shape of a union and a mesh stops. In Studio PLAY-154 brings the model.
local saved = workspace:FindFirstChild("Shapes", true) or model("same_shapes.rbxm")
saved.Parent = workspace
local kinds = saved:GetChildren()
table.sort(kinds, function(one, other)
	return one.Name < other.Name
end)
for _, shape in kinds do
	local parts, at = {}, shape.Position
	local function met(hit)
		table.insert(parts, if hit then `{near(hit.Distance)} normal {near(hit.Normal)}` else "nothing")
	end
	for _, from in { Vector3.new(0, 20, 0), Vector3.new(6.5, 20, 0.3), Vector3.new(7, 20, 2.4) } do
		met(workspace:Raycast(at + from, Vector3.new(0, -40, 0)))
	end
	for _, from in { Vector3.new(-20, 0.7, 0.4), Vector3.new(9, 9, 11), Vector3.new(1.1, -20, 1.3) } do
		met(workspace:Raycast(at + from, -from * 2))
	end
	met(workspace:Spherecast(at + Vector3.new(0, 20, 0), 1, Vector3.new(0, -40, 0)))
	met(workspace:Blockcast(CFrame.new(at + Vector3.new(0, 20, 0)), Vector3.one, Vector3.new(0, -40, 0)))
	show("rays at " .. shape.Name, table.concat(parts, "; "))
end
saved:Destroy()
tree:Destroy()
