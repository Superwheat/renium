-- What a look measures in a small made-up place: things in the world, the view
-- it picks of them, the camera it borrows for a frame, and a screen.
local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")

local Vector2, Color3 = roblox.Vector2, roblox.Color3
-- Two that Lune does not know.
local Enum = setmetatable({ MeshAttribute = {}, CompressionAlgorithm = {} }, { __index = roblox.Enum })
-- Lune has no FromNormalId, and its lookAt gives no turn for a look along +Z.
local Vector3 = setmetatable({
	FromNormalId = function(side)
		local axis = roblox.Vector3[if side.Value % 3 == 0 then "xAxis" elseif side.Value % 3 == 1 then "yAxis" else "zAxis"]
		return if side.Value < 3 then axis else -axis
	end,
}, { __index = roblox.Vector3 })
local CFrame = setmetatable({
	lookAt = function(from, to)
		local back = (from - to).Unit
		local right = Vector3.yAxis:Cross(back).Unit
		return roblox.CFrame.fromMatrix(from, right, back:Cross(right), back)
	end,
}, { __index = roblox.CFrame })
local PARENTS = {
	Part = { "BasePart", "PVInstance" },
	MeshPart = { "BasePart", "PVInstance" },
	WedgePart = { "BasePart", "PVInstance" },
	UnionOperation = { "PartOperation", "BasePart", "PVInstance" },
	SpawnLocation = { "BasePart", "PVInstance" },
	Shirt = { "Clothing" },
	Decal = { "FaceInstance" },
	Texture = { "Decal", "FaceInstance" },
	Model = { "PVInstance" },
	Frame = { "GuiObject" },
	CanvasGroup = { "GuiObject" },
	TextLabel = { "GuiObject" },
	TextButton = { "GuiObject", "GuiButton" },
	ImageLabel = { "GuiObject" },
	ScrollingFrame = { "GuiObject" },
	Script = { "LuaSourceContainer" },
	UIListLayout = { "UIGridStyleLayout" },
	ScreenGui = { "LayerCollector" },
	HingeConstraint = { "Constraint" },
	SpecialMesh = { "DataModelMesh" },
}

-- The parts in Workspace, until something is put elsewhere.
local standing
local Fake = {}
Fake.__index = function(self, key)
	return if key == "Parent" then rawget(self, "parent") else Fake[key]
end
Fake.__newindex = function(self, key, value)
	if key ~= "Parent" then
		rawset(self, key, value)
		return
	end
	standing = nil
	local old = rawget(self, "parent")
	if old then
		table.remove(old.children, table.find(old.children, self))
	end
	rawset(self, "parent", value)
	if value then
		table.insert(value.children, self)
	end
end
local function new(class, parent, props)
	local instance = setmetatable({ ClassName = class, Name = class, children = {}, parent = parent }, Fake)
	for key, value in props or {} do
		instance[key] = value
	end
	if parent then
		standing = nil
		table.insert(parent.children, instance)
	end
	return instance
end
function Fake:IsA(class)
	return self.ClassName == class or table.find(PARENTS[self.ClassName] or {}, class) ~= nil
end
function Fake:GetChildren()
	return table.clone(self.children)
end
function Fake:GetDescendants()
	local found = {}
	for _, child in self.children do
		table.insert(found, child)
		table.move(child:GetDescendants(), 1, 1e4, #found + 1, found)
	end
	return found
end
function Fake:QueryDescendants(selector)
	local class, off = string.match(selector, "^(%w+)(.*)$")
	local found = {}
	for _, instance in self:GetDescendants() do
		if instance:IsA(class) and (off == "" or instance.CanQuery == false) then
			table.insert(found, instance)
		end
	end
	return found
end
function Fake:FindFirstChild(name, deep)
	for _, child in if deep then self:GetDescendants() else self.children do
		if child.Name == name then
			return child
		end
	end
	return nil
end
function Fake:FindFirstChildWhichIsA(class, deep)
	for _, child in if deep then self:GetDescendants() else self.children do
		if child:IsA(class) then
			return child
		end
	end
	return nil
end
Fake.FindFirstChildOfClass = Fake.FindFirstChildWhichIsA
function Fake:IsDescendantOf(ancestor)
	local parent = self.Parent
	while parent and parent ~= ancestor do
		parent = parent.Parent
	end
	return parent ~= nil
end
function Fake:FindFirstAncestor(name)
	local parent = self.Parent
	while parent and parent.Name ~= name do
		parent = parent.Parent
	end
	return parent
end
function Fake:FindFirstAncestorWhichIsA(class)
	local parent = self.Parent
	while parent and not parent:IsA(class) do
		parent = parent.Parent
	end
	return parent
end
function Fake:FindFirstAncestorOfClass(class)
	local parent = self.Parent
	while parent and parent.ClassName ~= class do
		parent = parent.Parent
	end
	return parent
end
function Fake:GetExtentsSize()
	local low, high = Vector3.one * math.huge, Vector3.one * -math.huge
	for _, part in self:QueryDescendants("BasePart") do
		low, high = low:Min(part.CFrame.Position - part.Size / 2), high:Max(part.CFrame.Position + part.Size / 2)
	end
	return high - low
end
function Fake:Clone()
	local copy = setmetatable(table.clone(self), Fake)
	copy.children, copy.parent = {}, nil
	for _, child in self.children do
		child:Clone().Parent = copy
	end
	return copy
end
function Fake:ClearAllChildren()
	self.children = {}
end
function Fake:PivotTo(place)
	local from = self:GetPivot()
	for _, part in self:QueryDescendants("BasePart") do
		part.CFrame = place * from:ToObjectSpace(part.CFrame)
		part.Position = part.CFrame.Position
	end
end
function Fake:GetTags()
	return {}
end
function Fake:GetAttribute(name)
	return self.attributes and self.attributes[name]
end
function Fake:Destroy()
	self.Parent, self.destroyed = nil, true
end
function Fake:GetPivot()
	local part = self:QueryDescendants("BasePart")[1]
	return self.CFrame or self.WorldPivot or if part then part.CFrame else CFrame.new()
end

local function signal()
	local handlers = {}
	return {
		Connect = function(_, handler)
			handlers[handler] = true
			return { Disconnect = function()
				handlers[handler] = nil
			end }
		end,
		fire = function(...)
			for handler in table.clone(handlers) do
				handler(...)
			end
		end,
		count = function()
			local count = 0
			for _ in handlers do
				count += 1
			end
			return count
		end,
	}
end

local Workspace = new("Workspace", nil)
Workspace.DescendantAdded = signal()
local voxel = { Enum.Material.Air, 0, math.huge }
Workspace.Terrain = { ClassName = "Terrain", Name = "Terrain", Parent = Workspace, ReadVoxels = function(_, region)
	assert(region.Size.Magnitude > 0, "Region cannot be empty")
	local over = region.CFrame.Position.Y > voxel[3]
	return { { { if over then Enum.Material.Air else voxel[1] } } }, { { { if over then 0 else voxel[2] } } }
end }

local function solid(params)
	local parts = {}
	standing = standing or Workspace:QueryDescendants("BasePart")
	for _, part in standing do
		local named = false
		for _, one in params.list do
			named = named or part == one or part:IsDescendantOf(one)
		end
		if part.CanQuery ~= false and named == (params.FilterType == Enum.RaycastFilterType.Include) then
			table.insert(parts, part)
		end
	end
	return parts
end
local function filterParams()
	local list = {}
	return { list = list, AddToFilter = function(_, more)
		for _, one in if more.ClassName then { more } else more do
			table.insert(list, one)
		end
	end }
end
function Workspace.Raycast(_, from, way, params)
	local nearest, found = 1, nil
	for _, part in solid(params or { list = {} }) do
		local enter, leave = 0, 1
		local half, start = part.Size / 2, from - part.CFrame.Position
		local outside = false
		for _, axis in { { start.X, way.X, half.X }, { start.Z, way.Z, half.Z }, { start.Y, way.Y, half.Y } } do
			local at, along, most = axis[1], axis[2], axis[3]
			if math.abs(along) < 1e-9 then
				if math.abs(at) >= most then
					enter = 2
					break
				end
			else
				local first, second = (-most - at) / along, (most - at) / along
				enter, leave = math.max(enter, math.min(first, second)), math.min(leave, math.max(first, second))
			end
			outside = outside or math.abs(at) >= most
		end
		if outside and enter < leave and enter < nearest then
			nearest, found = enter, part
		end
	end
	return if found then { Instance = found, Position = from + way * nearest, Distance = way.Magnitude * nearest } else nil
end
function Workspace.GetPartBoundsInBox(_, box, size, params)
	local found = {}
	for _, part in solid(params) do
		local apart = (part.CFrame.Position - box.Position):Abs() - (part.Size + size) / 2
		if math.max(apart.X, apart.Y, apart.Z) < 0 then
			table.insert(found, part)
		end
	end
	return found
end

function Workspace.GetServerTimeNow()
	return 1000.25
end
function Workspace.GetPartBoundsInRadius(_, center, radius, params)
	return Workspace:GetPartBoundsInBox(CFrame.new(center), Vector3.one * 2 * radius, params or { list = {} })
end

local Players = new("Players", nil, { GetPlayerFromCharacter = function() end })
local Run = { running = false, RenderStepped = signal(), PreAnimation = signal(), Heartbeat = signal() }
function Run.IsRunning()
	return Run.running
end
Run.IsClient = Run.IsRunning
local bound = {}
function Run.BindToRenderStep(_, name, _, job)
	bound[name] = job
end
function Run.UnbindFromRenderStep(_, name)
	bound[name] = nil
end
local deferred = {}
local function frame()
	for _, job in bound do
		job()
	end
	Run.RenderStepped.fire()
	for _, job in deferred do
		job()
	end
	table.clear(deferred)
	local drawn = Workspace.CurrentCamera and table.clone(Workspace.CurrentCamera) or {}
	Run.PreAnimation.fire()
	Run.Heartbeat.fire()
	return drawn.CFrame, drawn.FieldOfView
end
local beats, beatsPerFrame = 0, 1
function Run.Heartbeat.Wait()
	beats += 1
	if beats % beatsPerFrame == 0 then
		frame()
	end
end

local arriving = {}
local ReplicatedStorage = new("ReplicatedStorage", nil)
local StarterGui = new("StarterGui", new("DataModel"), { ShowDevelopmentGui = true })
local CoreGui = new("CoreGui", nil)
local services = {
	RunService = Run,
	Players = Players,
	StarterGui = StarterGui,
	CoreGui = CoreGui,
	AnimationClipProvider = {},
	UserInputService = { TouchEnabled = false },
	GuiService = {
		TopbarInset = { Height = 0, Min = Vector2.new(), Max = Vector2.new() },
		GetInsetArea = function()
			return { Min = Vector2.new(0, -58), Max = Vector2.new(1874, 1022) }
		end,
	},
	Lighting = new("Lighting", new("DataModel"), {
		Brightness = 0,
		ClockTime = 0,
		Ambient = Color3.new(),
		GetSunDirection = function()
			return Vector3.new(0.6, 0.8, 0)
		end,
	}),
	EncodingService = {
		CompressBuffer = function(_, data)
			return data
		end,
		Base64Encode = function(_, data)
			return data
		end,
	},
	SerializationService = {
		SerializeInstancesAsync = function(_, copies)
			for index, copy in copies do
				assert(#copy.children == 0 and copy.Parent == nil)
				copies[index] = copy.Name
			end
			return buffer.fromstring(table.concat(copies, " "))
		end,
	},
	ContentProvider = {
		GetAssetFetchStatus = function(_, content)
			return { Name = if content == "rbxassetid://404" then "Failure" elseif arriving[content] then "Loading" else "Success" }
		end,
		PreloadAsync = function(_, objects)
			for _, object in objects do
				arriving[object.MeshId or object.Texture] = nil
			end
		end,
	},
	TextService = {
		GetTextBoundsAsync = function(_, ask)
			return Vector2.new(ask.Width, ask.Size * math.ceil(#ask.Text * ask.Size / 2 / ask.Width))
		end,
	},
	MaterialService = {
		GetMaterialVariant = function(_, material, name)
			return if material == Enum.Material.Slate and name == "Storm" then {} else nil
		end,
	},
	AssetService = {
		CreateEditableMeshAsync = function(_, content)
			assert(content.Uri == "axe", "Not allowed")
			return {
				Destroy = function() end,
				GetVertices = function()
					return { 11, 12, 13, 14 }
				end,
				GetFaces = function()
					return { 1 }
				end,
				BatchGetValues = function()
					return { Vector3.zero, Vector3.xAxis, Vector3.yAxis, Vector3.zAxis }
				end,
				BatchGetFaceAttributes = function()
					return { { 11, 12, 13, 14 } }
				end,
			}
		end,
		CreateEditableImageAsync = function(_, content)
			local corner = buffer.fromstring(if content == "rbxassetid://boxed" then "\0\0\0\255" else "\0\0\0\0")
			return { Size = Vector2.new(512, 512), Destroy = function() end, ReadPixelsBuffer = function()
				return corner
			end }
		end,
	},
	HttpService = {
		GenerateGUID = function()
			return tostring({})
		end,
	},
}
local delayed = {}
local tick = 0
local now = 0
local function clock()
	now += tick
	return now
end
local environment = {
	game = {
		ItemChanged = signal(),
		GetService = function(_, name)
			return (assert(services[name], name))
		end,
		FindFirstChild = function(_, name)
			return if name == "ReplicatedStorage" then ReplicatedStorage else nil
		end,
	},
	workspace = Workspace,
	os = { clock = clock },
	time = clock,
	Enum = Enum, Vector3 = Vector3, Vector2 = Vector2, CFrame = CFrame, Color3 = Color3, Region3 = roblox.Region3,
	RaycastParams = { new = filterParams }, OverlapParams = { new = filterParams },
	Content = { fromUri = function(uri)
		return uri
	end },
	Instance = { new = function(class)
		return new(class, nil, if class == "Part" then { CFrame = CFrame.new(), Position = Vector3.zero, Transparency = 0 } else nil)
	end },
	task = {
		spawn = function(job)
			coroutine.wrap(job)()
		end,
		defer = function(job)
			table.insert(deferred, job)
		end,
		delay = function(_, job, ...)
			local with = table.pack(...)
			table.insert(delayed, function()
				job(table.unpack(with, 1, with.n))
			end)
		end,
		wait = function() end,
	},
}
local function load(name, inside)
	return luau.load(fs.readFile(`tools/plugin_ws_bridge/{name}.module.luau`), { debugName = name, environment = inside or environment })()
end
local function pathOf(instance)
	local names = {}
	while instance and instance.ClassName ~= "PlayerGui" do
		table.insert(names, 1, instance.Name)
		instance = instance.Parent
	end
	return table.concat(names, ".")
end
local readsShapes = {}
local Looks, View, Effects = load("BridgeLooks"), load("BridgeView"), load("BridgeEffects")
local cutout = 0
local view
local looks = Looks.create({
	jointFaults = load("BridgeMachines").faults,
	followed = function(camera)
		return camera.follows or "Ann", camera.follows ~= nil
	end,
	rigFaults = function(target)
		return if target.Name == "Beast" then { { t = "its Head is anchored", w = 83 } } else {}
	end,
	rules = load("BridgeUiFaults"),
	effects = Effects,
	screenArea = function()
		return cutout, 58, Vector2.new(1920, 1080)
	end,
	pathOf = pathOf,
	element = function(root, path)
		local at = root
		for name in string.gmatch(path, "[^%.]+") do
			at = assert(at:FindFirstChild(name), name)
		end
		return at
	end,
	resolve = function(path)
		local rest, stored = string.gsub(path, "^game%.ReplicatedStorage%.", "")
		local at = if stored == 1 then ReplicatedStorage else Workspace
		for name in string.gmatch(string.gsub(rest, "^Workspace%.", ""), "[^%.]+") do
			at = at:FindFirstChild(name)
			if at == nil then
				return nil, `Path segment '{name}' not found`
			end
		end
		return at
	end,
	standIn = function(place, make)
		return view.standIn(place, make)
	end,
	shapes = function(params)
		return readsShapes.shapes(params)
	end,
})
readsShapes.from = {
	find = looks.find,
	things = looks.things,
	partsOf = looks.partsOf,
	box = looks.box,
	pathOf = pathOf,
}
readsShapes.shapes = load("BridgeShape").create(readsShapes.from).shapes
environment.script, environment.require = { Parent = { BridgeWhich = "BridgeWhich" } }, load
local visits = load("BridgeVisit")
local watched = true
local motion = load("BridgeMotion").create({ pathOf = pathOf })
function motion.watch(target)
	return function(start)
		return { { t = `{pathOf(target)} slides`, w = 70 } }, { played = { "Walk" }, from = start }
	end, function()
		watched = false
	end
end
local watchedViews, raised, ownLevel = 0, nil, 0
view = View.create({
	level = function()
		return raised or ownLevel
	end,
	bestLevel = 21,
	enlarge = function(undo, _, level)
		raised = level
		table.insert(undo, function()
			raised = nil
		end)
	end,
	find = looks.find,
	box = looks.box,
	element = function(across)
		return if across > 0.9 then StarterGui else nil
	end,
	motion = motion,
	unixMs = function()
		return 5000
	end,
	visit = visits.create({ all = function(path)
		return { (looks.find(path)) }
	end }),
	sight = visits.sight,
	inside = visits.inside,
	keepReal = function()
		watchedViews += 1
		return function()
			watchedViews -= 1
		end
	end,
	sounds = function()
		return function(start)
			return { start }, {}
		end, function() end
	end,
	load = looks.load,
	inTheWay = looks.inTheWay,
	isPlace = looks.isPlace,
	things = looks.things,
	effects = Effects,
	move = function(instance, parent)
		instance.Parent = parent
	end,
	unseen = function(change)
		local camera = Workspace.CurrentCamera
		local was = camera.FieldOfView
		change()
		camera.lenses = (camera.lenses or 0) + if camera.FieldOfView == was then 0 else 1
	end,
	pathOf = pathOf,
	ground = function(x, z)
		return if x < 1000 then Vector3.new(x, 7, z) else nil
	end,
	set = function(instance, property, value)
		instance[property] = value
	end,
})

local GRAY = Color3.fromRGB(163, 162, 165)
local function part(parent, name, position, size, props)
	local fields = {
		Name = name, CFrame = CFrame.new(position), Size = size, Transparency = 0, LocalTransparencyModifier = 0, CanCollide = true, CanQuery = true, Anchored = true,
		Color = Color3.fromRGB(200, 120, 60), Material = if props and props.class == "MeshPart" then Enum.Material.Plastic else Enum.Material.Wood, MaterialVariant = "", TextureID = "", MeshId = "", Shape = Enum.PartType.Block,
	}
	for key, value in props or {} do
		fields[key] = value
	end
	fields.Position = fields.CFrame.Position
	return new(props and props.class or "Part", parent, fields)
end
local function dummy(name, feet, turn, color)
	local model = new("Model", Workspace, { Name = name })
	local place = CFrame.new(feet) * CFrame.Angles(0, math.rad(turn or 0), 0)
	local skin = color or Color3.fromRGB(230, 200, 160)
	part(model, "Root", feet, Vector3.new(2, 2, 1), { CFrame = place * CFrame.new(0, 3, 0), Transparency = 1 })
	part(model, "Torso", feet, Vector3.new(2, 2, 1), { CFrame = place * CFrame.new(0, 3, 0), Color = skin })
	part(model, "Head", feet, Vector3.new(1, 1, 1), { CFrame = place * CFrame.new(0, 4.5, 0), Color = skin })
	part(model, "Legs", feet, Vector3.new(2, 2, 1), { CFrame = place * CFrame.new(0, 1, 0), Color = skin })
	new("Humanoid", model, { Sit = false, PlatformStand = false, Health = 100, GetState = function()
		return Enum.HumanoidStateType.Running
	end })
	return model
end

local hints = 0
local function told(target)
	local lines = {}
	local faults, rest = looks.world(target)
	for _, line in faults do
		local text, way = string.gsub(line.t, `; \`rbx bs "{target and pathOf(target)}" %-%-ground %-%-push\` sets down what stands out$`, "")
		hints += way
		table.insert(lines, text)
	end
	table.insert(lines, rest)
	return table.concat(lines, "\n")
end
local function expect(name, target, meant)
	local lines = told(target)
	assert(lines == meant, `{name}:\n  told  {lines}\n  meant {meant}`)
end

part(Workspace, "Baseplate", Vector3.new(0, -8, 0), Vector3.new(512, 16, 512))
local start = part(Workspace, "SpawnLocation", Vector3.new(0, 0.5, 60), Vector3.new(12, 1, 12), { class = "SpawnLocation", Enabled = true })

expect("a dummy that stands and faces the player", dummy("Good", Vector3.new(0, 0, 0), 180), "")
expect("a dummy in the ground", dummy("Deep", Vector3.new(40, -1.3, 0), 180), "Workspace.Deep: stands 1.3 studs deep in Workspace.Baseplate")
expect("a dummy in the air", dummy("High", Vector3.new(80, 1.5, 0), 180), "Workspace.High: floats 1.5 studs above Workspace.Baseplate")
expect("a dummy without colors", dummy("Black", Vector3.new(-40, 0, 0), 180, Color3.new()), "Workspace.Black: all of its parts are black")
expect("a shopkeeper with its back to the player", dummy("Back", Vector3.new(-5, 0, 30), 0), "Workspace.Back: shows its back to Workspace.SpawnLocation, 30 studs away")
local shopkeeper = Workspace:FindFirstChild("Back")
Players.GetPlayerFromCharacter = function(_, character)
	return if character == shopkeeper then new("Player") else nil
end
shopkeeper.Name = "Runner"
expect("a player who looks elsewhere", shopkeeper, "")
Players.GetPlayerFromCharacter = function() end
shopkeeper.Name = "Back"
expect("a tree above the grass", part(Workspace, "Tree", Vector3.new(100, 6, 100), Vector3.new(3, 10, 3)), "Workspace.Tree: floats 1.0 studs above Workspace.Baseplate")
expect("a rock let into the grass", part(Workspace, "Rock", Vector3.new(120, 2, 100), Vector3.new(6, 6, 6)), "")
expect("the same rock when it is asked about, deeper", part(Workspace, "Boulder", Vector3.new(120, 1, 120), Vector3.new(6, 6, 6)), "Workspace.Boulder: is 2.0 studs deep in Workspace.Baseplate")
local guard = dummy("Guard", Vector3.new(-80, 0, 0), 180)
guard:FindFirstChild("Legs").Name = "Left Leg"
part(guard, "Sword", Vector3.new(-78.5, 2, 0), Vector3.new(0.2, 5, 0.2))
expect("a guard whose sword reaches into the ground", guard, "")
local fallen = dummy("Fallen", Vector3.new(-100, 0, 0), 180)
fallen:FindFirstChildOfClass("Humanoid").Health = 0
expect("a dead one, wherever it fell", fallen, "")
expect("a coin over the ground", part(Workspace, "Coin", Vector3.new(130, 2, 100), Vector3.new(1, 1, 0.2)), "")
expect("a gem that hovers to be picked up", part(Workspace, "Gem", Vector3.new(135, 2.5, 100), Vector3.new(3, 3, 3)), "")
local ninja = dummy("Ninja", Vector3.new(-60, 0, 0), 180, Color3.new())
new("Shirt", ninja)
expect("a black skin under clothes", ninja, "")
local board = part(Workspace, "Board", Vector3.new(-200, 5, 0), Vector3.new(10, 10, 1))
local flush = part(Workspace, "Sign", Vector3.new(-200, 5, -0.5), Vector3.new(4, 4, 2), { Color = Color3.new(1, 0, 0) })
local flickers = "Workspace.Sign: its Back side lies in the same plane as Workspace.Board over 4.0 x 4.0 studs and looks different, so both flicker there; move one by 0.05"
expect("a sign whose back is flush with that of its board", flush, flickers)
flush.Color = board.Color
expect("one that looks like its board", flush, "")
flush.Color, flush.CFrame, flush.Size = Color3.new(1, 0, 0), board.CFrame, Vector3.new(12, 4, 1)
local lamp = part(Workspace, "Lamp", Vector3.new(-203, 5, -0.5), Vector3.new(1, 1, 2), { Color = Color3.new(0, 1, 0) })
flush.CFrame, flush.Size = CFrame.new(-200, 5, -0.5), Vector3.new(4, 4, 2)
expect("a board with a sign and a lamp", board, "Workspace.Board: its Back side lies in the same plane as Workspace.Sign over 4.0 x 4.0 studs and looks different, so both flicker there; move one by 0.05; 1 more: Workspace.Lamp")
lamp.Parent = nil
flush.CFrame, flush.Size = board.CFrame, Vector3.new(12, 4, 1)
expect("one through its board, flush on two sides", flush, "Workspace.Sign: its Back side lies in the same plane as Workspace.Board over 10.0 x 4.0 studs and looks different, so both flicker there; move one by 0.05")
flush.CFrame, flush.Size = CFrame.new(-200, 5, -0.45), Vector3.new(4, 4, 2)
expect("one that stands out by a little", flush, "")
flush.CFrame = CFrame.new(-200, 5, -0.5)
local cover = part(Workspace, "Cover", Vector3.new(-200, 5, 1), Vector3.new(10, 10, 1))
expect("one behind another board", flush, "")
cover.CFrame, cover.Size = CFrame.new(-200, 5, 1.5), Vector3.new(20, 20, 1)
expect("one with a board so close before it that nobody sees in between", flush, "")
cover.Parent = nil
assert(#looks.world(flush) == 1 and #looks.world(flush, true) == 0, "What is told with its shape is not told twice")
part(Workspace, "Pin", Vector3.new(-200, 5, -3), Vector3.new(1, 1, 1))
voxel = { Enum.Material.Water, 1, math.huge }
expect("a fish in the water", part(Workspace, "Fish", Vector3.new(140, 30, 140), Vector3.new(1, 1, 3), { CanCollide = false }), "")
voxel = { Enum.Material.Grass, 1, math.huge }
expect("a chest in the hill", part(Workspace, "Chest", Vector3.new(140, 30, 150), Vector3.new(3, 2, 2), { CanCollide = false }), "Workspace.Chest: is completely inside Workspace.Terrain, nobody can see it")
voxel = { Enum.Material.Air, 0, math.huge }
expect("a crate three studs up", part(Workspace, "Crate3", Vector3.new(230, 5, 100), Vector3.new(4, 4, 4)), "Workspace.Crate3: floats 3.0 studs above Workspace.Baseplate")
local unseen = { CanCollide = false, CanQuery = false, class = "MeshPart" }
expect("a creature that nothing can touch, high up", part(Workspace, "Hound", Vector3.new(240, 10, 100), Vector3.new(3, 3, 5), unseen), "Workspace.Hound: floats 8.5 studs above Workspace.Baseplate")
part(Workspace, "Table", Vector3.new(260, 4.4, 100), Vector3.new(6, 0.2, 6), unseen)
expect("a vase on a table that no query finds", part(Workspace, "Jug", Vector3.new(260, 6.5, 100), Vector3.new(1, 4, 1)), "")
expect("a mesh that did not come", part(Workspace, "Bust", Vector3.new(270, 1, 100), Vector3.new(2, 2, 2), { class = "MeshPart", MeshId = "rbxassetid://404" }), "Workspace.Bust: its meshes did not load, so nothing shows there")
expect("a cloud", part(Workspace, "Cloud", Vector3.new(130, 80, 100), Vector3.new(30, 8, 30)), "")
local shelf = part(Workspace, "Wall", Vector3.new(150, 10, 100), Vector3.new(20, 20, 2))
expect("a sign on a wall", part(Workspace, "Sign", Vector3.new(150, 3, 98.5), Vector3.new(4, 3, 1)), "")
expect("a lamp inside the wall", part(Workspace, "Lamp", Vector3.new(150, 10, 100), Vector3.new(1, 3, 1)), "Workspace.Lamp: is completely inside Workspace.Wall, nobody can see it")
expect("a mesh without a texture", part(Workspace, "Statue", Vector3.new(170, 4, 100), Vector3.new(4, 8, 4), { class = "MeshPart", Color = GRAY }), "Workspace.Statue: its meshes have no texture and the default gray")
expect("a mesh whose texture failed", part(Workspace, "Vase", Vector3.new(180, 4, 100), Vector3.new(4, 8, 4), { class = "MeshPart", TextureID = "rbxassetid://404" }), "Workspace.Vase: texture did not load (Failure)")
local board = part(Workspace, "Board", Vector3.new(150, 5, 101.6), Vector3.new(6, 4, 1))
new("Frame", new("SurfaceGui", board, { Enabled = true, Face = Enum.NormalId.Front }))
expect("a board with its text against the wall", board, "Workspace.Board: the Front side with its SurfaceGui is against Workspace.Wall")
local poster = part(Workspace, "Poster", Vector3.new(150, 12, 101.1), Vector3.new(3, 4, 0.2))
local back = new("Decal", poster, { Face = Enum.NormalId.Front, Transparency = 0 })
expect("a poster with its picture against the wall", poster, "Workspace.Poster: the Front side with its Decal is against Workspace.Wall")
new("Texture", poster, { Face = Enum.NormalId.Back, Transparency = 0 })
expect("one with a picture on its other side too", poster, "")
back.Face = Enum.NormalId.Top
expect("one whose pictures are free", poster, "")
local wide = part(Workspace, "Banner", Vector3.new(158, 16, 101.1), Vector3.new(30, 2, 0.2))
new("Decal", wide, { Face = Enum.NormalId.Front, Transparency = 0 })
expect("a banner that reaches beyond the wall", wide, "")
local framed = part(Workspace, "Framed", Vector3.new(300, 2, 100), Vector3.new(6, 4, 1))
new("Frame", new("SurfaceGui", framed, { Enabled = true, Face = Enum.NormalId.Front }))
part(Workspace, "Frame", Vector3.new(300, 2.5, 100), Vector3.new(8, 5, 2), { class = "UnionOperation" })
expect("a board in a union that is open in front of it", framed, "")

-- What was given no look, and what has one.
local bare = { Material = Enum.Material.SmoothPlastic, Color = Color3.fromRGB(255, 200, 0) }
local placeholder = "is one plain color all over (#ffc800) and looks like a placeholder: a second color, a rim, a mark or a material would make it look finished"
local disc = part(Workspace, "Disc", Vector3.new(-300, 1, 0), Vector3.new(0.4, 2, 2), bare)
expect("a coin that is one yellow disc", disc, `Workspace.Disc: {placeholder}`)
new("Decal", disc, { Face = Enum.NormalId.Top, Transparency = 0 })
expect("one with a picture on it", disc, "")
local figure = new("Model", Workspace, { Name = "Figure" })
local body = part(figure, "Body", Vector3.new(-320, 1, 0), Vector3.new(2, 2, 1), bare)
part(figure, "Head", Vector3.new(-320, 2.5, 0), Vector3.new(1, 1, 1), bare)
expect("a figure all in one color", figure, `Workspace.Figure: {placeholder}`)
body.Color = Color3.fromRGB(40, 60, 200)
expect("one in two colors", figure, "")
expect("a floor", part(Workspace, "Floor", Vector3.new(-380, 0.5, 0), Vector3.new(60, 1, 60), bare), "")
local pad = { class = "SpawnLocation", Material = bare.Material, Color = bare.Color }
expect("the pad every new place has", part(Workspace, "SpawnLocation", Vector3.new(-440, 0.5, 0), Vector3.new(12, 1, 12), pad), "")
local unseen = { Transparency = 1, CanCollide = false, Material = bare.Material, Color = bare.Color }
expect("a zone nobody sees", part(Workspace, "Zone", Vector3.new(-470, 2, 0), Vector3.new(8, 4, 8), unseen), "")

-- What a player should bump into.
local shown = #Workspace.children
local function relic(name, x, props)
	local model = new("Model", Workspace, { Name = name })
	for index = 0, 2 do
		part(model, "Slab", Vector3.new(x, 1 + 2 * index, -200), Vector3.new(5, 2, 5), props or { CanCollide = false })
	end
	return model
end
local ghostly = "players walk through it: CanCollide is off on every part of it"
expect("a relic that nothing stops at", relic("Relic", -220), `Workspace.Relic: {ghostly}`)
expect("one that a script holds in the air", relic("Follower", -240, { CanCollide = false, Anchored = false }), "")
expect("a pet that nothing meets", relic("Pet", -260, { CanCollide = false, CanQuery = false }), "")
expect("one of glass", relic("Vitrine", -200, { CanCollide = false, Material = Enum.Material.Glass }), "")
part(relic("Boxed", -180), "Blocker", Vector3.new(-180, 3, -200), Vector3.new(5, 6, 5), { Transparency = 1 })
expect("one with a clear block around it", Workspace:FindFirstChild("Boxed"), "")
part(Workspace, "Border", Vector3.new(-160, 3, -200), Vector3.new(6, 6, 6), { Transparency = 1 })
expect("one behind a clear block of its own", relic("Shut", -160), "")
for index = 1, 4 do
	relic(`Bush{index}`, -160 + 20 * index)
end
expect("one of many bushes", Workspace:FindFirstChild("Bush2"), "")
expect("a small one", part(Workspace, "Twig", Vector3.new(200, 1, -200), Vector3.new(2, 2, 2), { CanCollide = false }), "")
local function clear(from)
	for index = #Workspace.children, from + 1, -1 do
		Workspace.children[index].Parent = nil
	end
end
clear(shown)

-- Effects: what of them shows nothing, and how far what shows reaches.
local NumberRange = roblox.NumberRange
-- Lune's own reads a second number as 0.
local NumberSequence = { new = function(from, to)
	local point = roblox.NumberSequenceKeypoint.new
	return roblox.NumberSequence.new({ point(0, from), point(1, to or from) })
end }
local function emitter(parent, name, props)
	local fields = {
		Name = name, Enabled = true, Rate = 20, Lifetime = NumberRange.new(1, 1), Speed = NumberRange.new(10, 10), Drag = 0, Acceleration = Vector3.zero,
		SpreadAngle = Vector2.new(), EmissionDirection = Enum.NormalId.Top, Texture = "", LightEmission = 0, FlipbookLayout = Enum.ParticleFlipbookLayout.None,
		Size = NumberSequence.new(2, 0), Transparency = NumberSequence.new(0, 1), emitted = 0,
		Emit = function(self, count)
			self.emitted += count
		end,
	}
	for key, value in props or {} do
		fields[key] = value
	end
	return new("ParticleEmitter", parent, fields)
end
local function attachment(parent, name, position)
	return new("Attachment", parent, { Name = name, WorldPosition = position, WorldCFrame = CFrame.new(position) })
end
local function beam(parent, name, from, to)
	return new("Beam", parent, { Name = name, Enabled = true, Attachment0 = from, Attachment1 = to, Width0 = 2, Width1 = 2, CurveSize0 = 0, CurveSize1 = 0, Texture = "" })
end
local gate = part(Workspace, "Gate", Vector3.new(400, 1, 100), Vector3.new(2, 2, 2), { Material = Enum.Material.Slate, MaterialVariant = "Storm" })
local core = attachment(gate, "Core", Vector3.new(400, 1, 100))
emitter(core, "Glow")
beam(gate, "Ray", core, attachment(gate, "Top", Vector3.new(400, 1.5, 100)))
expect("a gate whose effects all show", gate, "")
local box, size, inner, solid = looks.box(gate)
assert(box.Position == Vector3.new(400, 2, 100) and size == Vector3.new(2, 4, 2), "The glow above it is in the picture, as far as the gate stays large")
assert(inner == Vector3.new(0, -1, 0) and solid == Vector3.new(2, 2, 2), "and what has to be seen is the gate")
box, size = looks.box(core)
assert(box.Position == Vector3.new(400, 6, 100) and size == Vector3.new(2, 12, 2), "An attachment is as large as what it emits")
gate.Material = Enum.Material.Wood
beam(gate, "Broken", core, nil)
emitter(core, "Square", { Texture = "rbxassetid://404" })
emitter(core, "Hidden", { Transparency = NumberSequence.new(1) })
emitter(core, "Popping", { Rate = 900 })
emitter(core, "Puff", { Size = NumberSequence.new(2), Transparency = NumberSequence.new(0), FlipbookLayout = Enum.ParticleFlipbookLayout.Grid4x4 })
emitter(core, "Nitro", { Size = NumberSequence.new(2), Transparency = NumberSequence.new(0), Lifetime = NumberRange.new(0.1, 0.2) })
emitter(core, "Flat", { Size = NumberSequence.new(2), Transparency = NumberSequence.new(0) })
emitter(new("Folder", gate), "Lost")
new("SurfaceAppearance", gate)
expect(
	"effects that show nothing or look cheap",
	gate,
	"Workspace.Gate.Folder.Lost: draws nothing: its parent is a Folder, not a part or an attachment\n"
		.. "Workspace.Gate.SurfaceAppearance: draws nothing: only a MeshPart takes a SurfaceAppearance, and its parent is a Part\n"
		.. "Workspace.Gate.Broken: draws nothing: Attachment1 not set\n"
		.. "Workspace.Gate.Core.Hidden: draws nothing: Transparency is 1 all its life\n"
		.. "Workspace.Gate.Core.Square: texture did not load (Failure)\n"
		.. "Workspace.Gate: MaterialVariant Storm does not show: MaterialService has none of that name for Wood\n"
		.. "Workspace.Gate.Core.Popping: Rate 900: Roblox emits at most 400 a second from one emitter, 100 on phones\n"
		.. "Workspace.Gate.Core.Flat: its particles vanish at once when their time is over; end Transparency at 1 or Size at 0"
)

-- Particles that show as black squares.
local squares = emitter(core, "Smoke", { Texture = "rbxassetid://boxed", LightEmission = 0.2 })
expect(
	"black squares",
	squares,
	"Workspace.Gate.Core.Smoke: each particle shows as a black square: its texture has a black background instead of a clear one, which LightEmission 0.2 does not hide; LightEmission=1 does, or take a texture with a clear background"
)
squares.LightEmission = 1
expect("the same in the light of its own", squares, "")
squares.LightEmission, squares.Texture = 0.2, "rbxassetid://clear"
expect("a texture with a clear background", squares, "")

-- Particles that come out behind a wall, or fall through a roof into a room.
shown = #Workspace.children
local stove = part(Workspace, "Stove", Vector3.new(700, 2, 100), Vector3.new(2, 4, 2))
local jet = emitter(stove, "Steam", { EmissionDirection = Enum.NormalId.Front, Speed = NumberRange.new(20) })
expect("steam in the open", jet, "")
local partition = part(Workspace, "Partition", Vector3.new(700, 5, 92), Vector3.new(20, 10, 1))
expect("steam through a wall", jet, "Workspace.Stove.Steam: 100 % of its particles fly through Workspace.Partition and show up to 6 studs behind it")
jet.Speed = NumberRange.new(11)
expect("steam that is gone at the wall", jet, "")
jet.Speed, partition.Transparency = NumberRange.new(20), 0.5
expect("steam behind glass", jet, "")
local cloud = part(Workspace, "RainCloud", Vector3.new(800, 40, 100), Vector3.new(60, 1, 60))
part(Workspace, "Yard", Vector3.new(800, -1, 100), Vector3.new(90, 2, 90))
local rain = emitter(cloud, "Rain", { Speed = NumberRange.new(0), Acceleration = Vector3.new(0, -400, 0) })
expect("rain on the ground", rain, "")
part(Workspace, "Roof", Vector3.new(800, 12, 100), Vector3.new(30, 1, 30))
expect("rain in a house", rain, "Workspace.RainCloud.Rain: 36 % of its particles fly through Workspace.Roof and show up to 11 studs behind it")
rain.LockedToPart = true
expect("a glow that goes along with its part", rain, "")
clear(shown)

-- A folder is asked about for the things in it.
local props = new("Folder", Workspace, { Name = "Props" })
for index = 1, 15 do
	part(props, `Cone{index}`, Vector3.new(-200 + index * 6, 1.3 + index / 10, 200), Vector3.new(2, 2, 2))
end
part(props, "Barrier", Vector3.new(-200, 10, 180), Vector3.new(8, 3, 1))
part(props, "Keg", Vector3.new(-180, 1, 180), Vector3.new(2, 2, 2))
part(props, "Pole", Vector3.new(-160, -1, 180), Vector3.new(1, 5, 1))
part(props, "Sky", Vector3.new(-160, 300, 180), Vector3.new(1, 5, 1))
expect(
	"the props of a map",
	props,
	"Workspace.Props.Pole: is 3.5 studs deep in Workspace.Baseplate\n"
		.. "Workspace.Props.Barrier: floats 8.5 studs above Workspace.Baseplate; 15 further float like others of their kind or what is around them: 15 Cone by 0.4 to 1.8\n"
		.. "2 of 19 things stand on or in what is below them; nothing within 50 studs below: 1"
)

-- What is set down, with what stands on it, and what is left where it is.
local heights = {}
local function setDown(name, paths, found, meant)
	local result = looks.ground({ paths = paths, found = found })
	local lines = { result.error }
	for _, move in result.moves or {} do
		table.insert(lines, string.format("%s %+.1f onto %s", move.p, move.by, move.on))
		local parts = 0
		for _, height in move.parts do
			parts += height[2]
		end
		heights[move.p] = parts
	end
	table.move(result.left or {}, 1, #(result.left or {}), #lines + 1, lines)
	assert(table.concat(lines, "\n") == meant, `{name}:\n{table.concat(lines, "\n")}`)
end

part(Workspace, "Field", Vector3.new(100, -8, 1150), Vector3.new(512, 16, 512))
-- A town: what holds what, what is ground, and what stands out where.
local town = new("Folder", Workspace, { Name = "Town" })
local function folder(name)
	return new("Folder", town, { Name = name })
end
local BLOCK = Vector3.new(4, 4, 4)
local woods = folder("Woods")
for index = 1, 8 do
	local tree = new("Model", woods, { Name = `Pine{index}` })
	local up = if index == 5 then 3 else 0
	part(tree, "Trunk", Vector3.new(index * 8, 5 + up, 1000), Vector3.new(2, 10, 2))
	part(tree, "Crown", Vector3.new(index * 8, 15 + up, 1000), Vector3.new(12, 14, 12))
end
local yard = folder("Yard")
part(yard, "Box", Vector3.new(0, 7, 1200), BLOCK)
part(yard, "Load", Vector3.new(0, 11, 1200), BLOCK)
part(yard, "Cup", Vector3.new(0, 13.5, 1200), Vector3.one)
part(yard, "Sunk", Vector3.new(30, 0.5, 1200), Vector3.new(4, 8, 4))
part(yard, "Falling", Vector3.new(60, 7, 1200), BLOCK, { Anchored = false })
part(yard, "Tumbling", Vector3.new(80, 10, 1200), BLOCK, { Anchored = false })
local house = folder("House")
part(house, "Wall", Vector3.new(100, 10, 1200), Vector3.new(1, 20, 20))
part(house, "Ceiling", Vector3.new(110, 20.5, 1200), Vector3.new(21, 1, 20))
part(house, "Lamp", Vector3.new(110, 18.5, 1200), Vector3.new(1, 3, 1))
local hill = folder("Hill")
part(hill, "Wedge", Vector3.new(208, -1, 1208), Vector3.new(20, 10, 20), { class = "WedgePart" })
part(hill, "Hut", Vector3.new(200, 9, 1200), Vector3.new(30, 10, 30))
part(hill, "Pillared", Vector3.new(200, 9, 1300), Vector3.new(30, 10, 30))
part(hill, "Rock", Vector3.new(208, 2, 1308), Vector3.new(20, 4, 20))
part(hill, "Pillar", Vector3.new(187, 2, 1287), Vector3.new(2, 4, 2))
part(hill, "Pillar", Vector3.new(213, 2, 1287), Vector3.new(2, 4, 2))
part(hill, "Pillar", Vector3.new(187, 2, 1313), Vector3.new(2, 4, 2))
local street = folder("Street")
for index = 1, 12 do
	part(street, `Car{index}`, Vector3.new(index * 12, if index == 7 then 10.5 else 2, 1050), Vector3.new(6, 4, 8))
	part(street, "Lantern", Vector3.new(index * 12, 14, 1062), Vector3.one)
end
part(street, "Container", Vector3.new(114, 10, 1050), Vector3.new(6, 20, 8))
street.children[17].CFrame += Vector3.yAxis * 10
for index = 1, 30 do
	part(street, `Crate{index}`, Vector3.new(index * 5, 6 + index / 10, 1075), BLOCK)
end
new("HingeConstraint", street.children[1], { Name = "Hinge", Enabled = true })
expect("the cars of a street that hang in the air", street, [[
Workspace.Town.Street.Car9: has 10.0 studs of air above Workspace.Field and only touches something beside it, while most of the 12 of its kind stand
Workspace.Town.Street.Car7: floats 8.5 studs above Workspace.Field, while most of the 12 of its kind stand; 42 further float like others of their kind or what is around them: 30 Crate by 4.1 to 7.0, 12 Lantern by 13.5
Workspace.Town.Street.Car1.Hinge: has no Attachment0, so it does nothing
11 of 55 things stand on or in what is below them; air below, but touching something: 1 (Car9 10.0)]])
setDown("a street", { "Workspace.Town.Street" }, false, [[
Workspace.Town.Street.Car7 -8.5 onto Workspace.Field
Workspace.Town.Street: 42 further things float like others of their kind or what is around them: 30 Crate by 4.1 to 7.0, 12 Lantern by 13.5; `--where 'NAME'` sets a kind down too
Workspace.Town.Street: up, but touching something beside it, so set down only by name: Car9 10.0]])
street.Parent = nil
expect(
	"a town",
	town,
	"Workspace.Town.Woods.Pine5: floats 3.0 studs above Workspace.Field, while most of the 8 of its kind stand; 1 more: Yard.Box 5.0\n"
		.. "Workspace.Town.Hill.Hut: rests on Workspace.Town.Hill.Wedge on one side and hangs 4.0 studs above the ground on the other\n"
		.. "18 of 23 things stand on or in what is below them; air below, but touching something: 1 (House.Lamp 17.0); air below, but not anchored: 2 (Yard.Tumbling 8.0, Yard.Falling 5.0); wide floors and loose wedges taken for the ground: 1"
)
tick = 0.3
expect(
	"what two seconds are enough for",
	woods,
	"Workspace.Town.Woods.Pine5: floats 3.0 studs above Workspace.Field, while most of the 6 of its kind stand\n"
		.. "5 of 6 things stand on or in what is below them; 2 more were not looked at in 2 seconds (2 in Workspace.Town.Woods); the same look again goes on with them"
)
-- A part of a folder does not tell what stands out in all of it.
tick = 1.5
setDown("what is not seen whole", { "Workspace.Town.Woods" }, false, [[
Workspace.Town.Woods: nothing was set down, 3 of its things were not looked at in 8 seconds (3 in Workspace.Town.Woods); name folders or things in it]])
tick = 0
expect("the same look again", woods, "Workspace.Town.Woods.Pine5: floats 3.0 studs above Workspace.Field, while most of the 8 of its kind stand\n7 of 8 things stand on or in what is below them")

setDown("a folder", { "Workspace.Town" }, false, [[
Workspace.Town.Woods.Pine5 -3.0 onto Workspace.Field
Workspace.Town.Yard.Box -5.0 onto Workspace.Field
Workspace.Town.Yard.Load -5.0 onto Workspace.Town.Yard.Box
Workspace.Town.Yard.Cup -5.0 onto Workspace.Town.Yard.Load]])
assert(heights["Workspace.Town.Woods.Pine5"] == 8 + 18, "Every part of what goes down is told")
setDown("what is only elsewhere", { "Workspace.Town.Box" }, false, "Path segment 'Box' not found")
setDown("the usual gap of a folder", { "Workspace.Props" }, false, [[
Workspace.Props.Barrier -8.5 onto Workspace.Baseplate
Workspace.Props: 15 further things float like others of their kind or what is around them: 15 Cone by 0.4 to 1.8; `--where 'NAME'` sets a kind down too]])
setDown("what a search found", { "Workspace.Town.Yard.Sunk", "Workspace.Town.Yard.Falling", "Workspace.Town.House.Lamp", "Workspace.Props.Sky" }, true, [[
Workspace.Town.Yard.Sunk +3.5 onto Workspace.Field
Workspace.Town.Yard.Falling: 5.0 studs up, but not anchored
Workspace.Town.House.Lamp: 17.0 studs up, but touches something beside it
Workspace.Props.Sky: nothing is within 50 studs below it]])
part(Workspace, "Sunken", Vector3.new(-100, -8, 1350), Vector3.new(3, 2, 2))
voxel = { Enum.Material.Grass, 1, 0 }
setDown("what lies wholly in the ground", { "Workspace.Sunken" }, false, "Workspace.Sunken +9.0 onto Workspace.Field")
voxel = { Enum.Material.Air, 0, math.huge }

-- Edit tells what changed since the last picture, once, a whole model as one.
looks.watch()
assert(told(nil) == "", "Nothing changed yet")
local fresh = dummy("Fresh", Vector3.new(60, -1, 40), 180)
Workspace.DescendantAdded.fire(fresh)
for _, piece in fresh.children do
	Workspace.DescendantAdded.fire(piece)
end
for _, piece in Workspace:FindFirstChild("High").children do
	environment.game.ItemChanged.fire(piece, "CFrame")
end
expect("added and moved models", nil, "Workspace.Fresh: stands 1.0 studs deep in Workspace.Baseplate\nWorkspace.High: floats 1.5 studs above Workspace.Baseplate")
expect("told once", nil, "")
local village = new("Model", Workspace, { Name = "Village" })
part(village, "Floor", Vector3.new(-150, 0.5, -100), Vector3.new(120, 1, 120))
part(village, "Lantern", Vector3.new(-150, 7, -100), Vector3.new(1, 10, 1))
for _, piece in { village, unpack(village.children) } do
	Workspace.DescendantAdded.fire(piece)
end
expect("a lantern in a village built in one go", nil, "Workspace.Village.Lantern: floats 1.0 studs above Workspace.Village.Floor")
for index = 1, 2100 do
	Workspace.DescendantAdded.fire(new("Part", nil, {}))
end
assert(Workspace.DescendantAdded.count() == 0, "A pull of a whole place is not followed")
expect("after a pull", nil, "")
assert(Workspace.DescendantAdded.count() == 1, "Followed again after the next picture")
looks.unwatch()

-- The view: from the front, all of it in the picture, around what hides it.
local function free()
	return nil
end
local good = View.choose(Vector3.new(2, 5, 1), nil, 16 / 9, free)
assert(good.position.Z < 0 and good.position.Y > 0 and good.fov == 70, "A free thing is seen from its front, a little above")
for index, size in { Vector3.new(2, 5, 1), Vector3.new(80, 2, 40), Vector3.new(4, 60, 4), Vector3.new(80, 2, 40), Vector3.new(4, 60, 4) } do
	-- The last two pictures are a square and a banner.
	local shape = if index == 4 then 1 elseif index == 5 then 4 else 16 / 9
	local chosen = View.choose(size, 70, shape, free)
	local eye = CFrame.lookAt(chosen.position, Vector3.zero)
	local most = 0
	for _, x in { -1, 1 } do
		for _, y in { -1, 1 } do
			for _, z in { -1, 1 } do
				local at = eye:PointToObjectSpace(size / 2 * Vector3.new(x, y, z))
				local tall = math.tan(math.rad(35)) * -at.Z
				most = math.max(most, math.abs(at.Y) / tall, math.abs(at.X) / tall / shape)
			end
		end
	end
	assert(most > 0.8 and most < 0.95, `{size} fills {most} of the picture`)
end
local behind = View.choose(Vector3.new(2, 5, 1), nil, 16 / 9, function(_, to)
	return if to.Z < 1 then "Wall" else nil
end)
assert(behind.hidden == nil and behind.position.Z > 1, "A wall in front: seen from behind")
local tight = View.choose(Vector3.new(2, 5, 1), nil, 16 / 9, function(_, to)
	return if to.Magnitude > 4.3 then "Wall" else nil
end)
assert(tight.hidden == nil and tight.fov == 100, "A small room: nearer with a wider lens")
local shut = View.choose(Vector3.new(2, 5, 1), nil, 16 / 9, function(from)
	return if from.Y > 0 then "Roof" else nil
end)
assert(shut.hidden == "Roof" and shut.seen == 2, "Hidden from everywhere: the clearest side and what hides it")

-- In Edit the camera is set and put back; in Play it is lent for each frame.
local function camera()
	return new("Camera", nil, {
		CameraType = Enum.CameraType.Custom, CFrame = CFrame.new(1, 2, 3), Focus = CFrame.new(4, 5, 6), FieldOfView = 70, ViewportSize = Vector2.new(1920, 1080),
		WorldToViewportPoint = function(self, point)
			return nil, self.CFrame:PointToObjectSpace(point).Z < 0
		end,
	})
end
local eye = camera()
eye.Parent, Workspace.CurrentCamera = Workspace, eye
local shot = view.cameraCapture({ action = "prepare", path = "Good", hideUi = true }, nil, "lease")
assert(shot.ok and shot.held and shot.lookAt == "Workspace.Good" and shot.note == nil, shot.error or "The camera holds in Edit")
assert(not StarterGui.ShowDevelopmentGui)
assert(eye.CFrame == CFrame.new(1, 2, 3) and eye.FieldOfView == 70 and eye.CameraType == Enum.CameraType.Custom, "Who works in Edit keeps their view")
assert((frame().Position - Vector3.new(shot.from[1], shot.from[2], shot.from[3])).Magnitude < 0.01, "The frame shows what was asked for")
assert(eye.CFrame == CFrame.new(1, 2, 3))
local shown = view.cameraCapture({ action = "name", token = shot.token, points = { { 0.5, 0.5 }, { 0.5, 0.01 }, { 0.95, 0.5 } } })
assert(table.concat(shown.names, " ") == "Workspace.Good.Torso the sky DataModel.StarterGui", table.concat(shown.names, " "))
assert(view.cameraCapture({ action = "restore", token = shot.token }, nil, "other").ok == false)
assert(view.cameraCapture({ action = "restore", token = shot.token }, nil, "lease").ok)
assert(eye.CFrame == CFrame.new(1, 2, 3) and eye.CameraType == Enum.CameraType.Custom and StarterGui.ShowDevelopmentGui)

-- What fills the picture only from far off is seen without the air of the place.
local haze = new("Atmosphere", services.Lighting, { Density = 0.4 })
local ridge = part(Workspace, "Ridge", Vector3.new(0, 0, 9000), Vector3.new(900, 200, 40))
for _, case in {
	{ { path = "Workspace.Ridge" }, true, "without the haze or fog of the place, which hides what is %d+ studs away" },
	{ { path = "Workspace.Ridge", aspect = 1 }, true, "without the haze" },
	{ { path = "Workspace.Good" }, nil, "^$" },
	{ { path = "Workspace.Ridge", position = { 0, 90, 8000 } }, nil, "^$", 21 },
	{ { path = "Workspace.Ridge", position = { 0, 90, 8000 } }, nil, "^drawn at graphics level 21, not at the 8 that is set, .*; %-%-level 8 keeps it$", 21, 8 },
	{ { path = "Workspace.Ridge", position = { 0, 90, 8000 }, level = 3 }, nil, "^$", 3 },
	{ { path = "Workspace.Ridge", position = { 0, 90, 8000 }, watch = true }, nil, "^a low render quality does not draw what is 1004 studs away; `rbx gfx max` does$" },
	{ { path = "Workspace.Ridge", position = { 0, 90, 8000 }, clear = true }, true, "without the haze" },
} do
	ownLevel = case[5] or 0
	local seen = view.cameraCapture(setmetatable(case[1], { __index = { action = "prepare" } }), nil, "lease")
	assert(seen.ok and seen.clear == case[2] and string.find(seen.note or "", case[3]), seen.error or `{seen.clear} {seen.note}`)
	assert(haze.Density == (if case[2] then 0 else 0.4), "The air is as the picture needs it")
	assert(raised == (if case[2] then 21 else case[4]), `Drawn at {raised}`)
	assert(seen.level == (if case[1].watch then 0 else nil), "Only a film tells its level")
	view.release()
	assert(haze.Density == 0.4, "and is put back")
end
ridge.Parent, haze.Parent = nil, nil

for note, from in {
	["Workspace.Board hides it from there"] = { -200, 5, 30 },
	[""] = { -200, 5, -30 },
} do
	local seen = view.cameraCapture({ action = "prepare", path = "Workspace.Pin", position = from }, nil, "lease")
	assert(seen.ok and (seen.note or "") == note, seen.error or seen.note)
	view.release()
end
-- A room, and the house around it.
local function shell(parent, wide: number, high: number, deep: number)
	for _, side in { { 0, -1, 0 }, { 0, 1, 0 }, { 1, 0, 0 }, { -1, 0, 0 }, { 0, 0, 1 }, { 0, 0, -1 } } do
		local out = Vector3.new(side[1], side[2], side[3])
		local size = Vector3.new(wide, high, deep)
		part(parent, "Side", Vector3.new(5000, 20, 0) + out * (size - Vector3.one) / 2, size + (Vector3.one - size) * out:Abs())
	end
end
local hallway = new("Model", Workspace, { Name = "Hallway" })
shell(hallway, 40, 12, 24)
local outdoors = view.cameraCapture({ action = "prepare", path = "Workspace.Hallway" }, nil, "lease")
assert(outdoors.ok and outdoors.note == nil and math.abs(outdoors.from[3]) > 12, outdoors.note)
view.release()
local indoors = view.cameraCapture({ action = "prepare", path = "Workspace.Hallway", visit = 1 }, nil, "lease")
assert(indoors.note == "from inside it" and math.abs(indoors.from[1] - 5000) < 20 and math.abs(indoors.from[2] - 20) < 1, indoors.note)
view.release()
local around = new("Model", Workspace, { Name = "House" })
shell(around, 44, 16, 28)
indoors = view.cameraCapture({ action = "prepare", path = "Workspace.Hallway" }, nil, "lease")
assert(indoors.note == "from inside it, as Workspace.House.Side hides it from outside" and math.abs(indoors.from[3]) < 12, indoors.note)
view.release()
around:Destroy()
hallway:Destroy()

-- A picture shows the asked degrees also where it is cut out of the view, whose
-- lens is then wider, and no more than the widest lens gives.
for _, case in {
	{ {}, 40, 40 },
	{ { aspect = 1 }, 40, 40 },
	{ { aspect = 32 / 9 }, 40, 72.1 },
	{ { aspect = 32 / 9, whole = true }, 40, 40 },
	{ { aspect = 32 / 9, fov = 110 }, 81.8, 120 },
} do
	local params, degrees, lens = case[1], case[2], case[3]
	for _, from in { false, { -200, 5, -30 } } do
		local asked = { action = "prepare", path = "Workspace.Pin", position = from or nil, fov = params.fov or 40, aspect = params.aspect, whole = params.whole }
		local seen = view.cameraCapture(asked, nil, "lease")
		local _, drawn = frame()
		assert(seen.ok and math.abs(seen.fov - degrees) < 0.05 and math.abs(drawn - lens) < 0.05, seen.error or `{seen.fov} degrees with a lens of {drawn}`)
		view.release()
	end
end

local close = view.cameraCapture({ action = "prepare", lookAt = { -200, 5, 10 }, position = { -200, 5, 2 } }, nil, "lease")
assert(close.note == nil, close.note)
view.release()
close = view.cameraCapture({ action = "prepare", lookAt = { -200, 5, -20 }, position = { -200, 5, 2 } }, nil, "lease")
assert(close.note == "Workspace.Board hides that point from there; the camera: Workspace.Board is right in front of it and fills 100 % of the picture", close.note)
view.release()

local wrong = view.cameraCapture({ action = "prepare", path = "Nobody", hideUi = true }, nil, "lease")
assert(not wrong.ok and string.find(wrong.error, "Nobody") and StarterGui.ShowDevelopmentGui, "A wrong path leaves nothing hidden")
local map = new("Folder", Workspace, { Name = "Map" })
local crate = part(map, "Crate", Vector3.new(0, 2, -40), Vector3.new(4, 4, 4))
part(crate, "Crate", Vector3.new(0, 2, -40), Vector3.new(4, 4, 4))
local nested = view.cameraCapture({ action = "prepare", path = "Workspace.Crate", position = { 0, 10, -60 }, fov = 30 }, nil, nil)
eye.lenses = 0
assert(frame() and eye.lenses == 2, "Another lens for a frame is no edit of the place")
assert(nested.ok and nested.lookAt == "Workspace.Map.Crate" and nested.at[3] == -40 and nested.fov == 30 and math.abs(nested.from[3] + 60) < 1e-3, "The only Crate in the place, from the given point")
assert(view.release() == 1 and eye.FieldOfView == 70)
for path, meant in { [false] = "0 6 60 to 0 6 40", ["Workspace.Map.Crate"] = "0 6 60 to 0 2 -40" } do
	shot = view.cameraCapture({ action = "prepare", path = path or nil, stand = "spawn" }, nil, nil)
	local at, look = shot.from, frame().LookVector
	local to = if path then Vector3.new(0, 2, -40) else Vector3.new(0, 6, 40)
	assert(shot.ok and `{at[1]} {at[2]} {at[3]} to {to.X} {to.Y} {to.Z}` == meant, shot.error or `{at[1]} {at[2]} {at[3]}`)
	assert(look:Dot((to - Vector3.new(0, 6, 60)).Unit) > 0.999, "The eyes of a player at the spawn")
	view.release()
end
start.Enabled = false
wrong = view.cameraCapture({ action = "prepare", stand = "spawn" }, nil, nil)
assert(not wrong.ok and string.find(wrong.error, "no enabled SpawnLocation"), wrong.error)
start.Enabled = true
local eyes = view.cameraCapture({ action = "prepare", position = { 40, 60 }, lookAt = { 40, 20 } }, nil, nil)
assert(eyes.ok and table.concat(eyes.from, " ") == "40 12 60", "From the eyes of a player on the ground")
view.release()
assert(string.find(view.cameraCapture({ action = "prepare", lookAt = { 2000, 20 } }, nil, nil).error, "there is no ground at 2000,20", 1, true))

-- What is stored outside Workspace is copied beside the map for the picture.
local models = new("Folder", ReplicatedStorage, { Name = "Models" })
local axe = part(models, "Axe", Vector3.new(5, 5, 5), Vector3.new(1, 4, 1), { class = "MeshPart", MeshId = "axe", Anchored = false })
part(models, "Mug", Vector3.new(5, 5, 5), Vector3.new(1, 1, 1))
arriving.axe = true
shot = view.cameraCapture({ action = "prepare", path = "ReplicatedStorage.Models.Axe", light = true }, nil, "lease")
assert(shot.ok and shot.lookAt == "ReplicatedStorage.Models.Axe" and shot.at == nil and not arriving.axe and shot.note == nil, shot.error or shot.note)
local copy = eye.children[1].children[1].children[1]
assert(copy.Name == "Axe" and copy ~= axe and copy.Anchored and copy.Position.X > 1000 and services.Lighting.Brightness > 0, "A lit copy far from the map")
assert(Vector3.new(shot.from[1], shot.from[2], shot.from[3]).Magnitude < 20, "Told from the thing itself")
expect("a stored thing is not judged by what stands where it is stored", axe, "")
assert(view.cameraCapture({ action = "restore", token = shot.token }, nil, "lease").ok)
assert(#eye.children == 0 and services.Lighting.Brightness == 0 and axe.Position == Vector3.new(5, 5, 5))
shot = view.cameraCapture({ action = "prepare", path = "ReplicatedStorage.Models" }, nil, "lease")
assert(shot.ok and shot.note == "from the top left, with the studs of each: Axe 1x4x1, Mug 1x1x1", shot.error or shot.note)
local left, right = eye.children[1].children[1].children[1], eye.children[1].children[2].children[1]
assert(left.Position.X - right.Position.X >= 1 and math.abs(left.Position.Y - right.Position.Y) < 2, "Side by side")
view.release()

-- All sides of the things at once, each on a copy turned to the camera, and
-- their shapes as Renium judges them.
local function sidesShown(first, path)
	local compass = new("ScreenGui", CoreGui, { Name = "ViewSelectorScreenGui", Enabled = true })
	arriving.axe = true
	shot = view.cameraCapture({ action = "prepare", path = path or "ReplicatedStorage.Models", around = first }, nil, "lease")
	assert(shot.ok, shot.error)
	assert(not compass.Enabled, "Studio's compass is not in the picture")
	assert(path or first > 1 or not arriving.axe, "The picture waits for its meshes")
	local from, lens = frame()
	local shelf = eye.children[1]
	local copies = shelf.children
	local columns = if #copies > 16 then 8 else 4
	local lines, sides = #copies / columns, {}
	for index, slot in copies do
		local shown = slot:QueryDescendants("BasePart")[1]
		local at = from:PointToObjectSpace(shown.Position)
		local tall = -at.Z * math.tan(math.rad(lens) / 2)
		local wide = tall * eye.ViewportSize.X / eye.ViewportSize.Y
		local column, line = (at.X / wide + 1) / 2 * columns, (1 - at.Y / tall) / 2 * lines
		assert(math.abs(column - (index - 1) % columns - 0.5) < 0.01 and math.abs(line - (index - 1) // columns - 0.5) < 0.01, `Copy {index} is at {column}, {line}`)
		local side = shown.CFrame:PointToObjectSpace(from.Position).Unit
		local function sign(number)
			return if number > 0.35 then "+" elseif number < -0.35 then "-" else "0"
		end
		table.insert(sides, sign(side.X) .. sign(side.Y) .. sign(side.Z))
		assert(math.max(shown.Size.X, shown.Size.Y) < 2 * tall / lines, "It is whole in its place")
	end
	view.release()
	assert(compass.Enabled and shelf.destroyed, "The compass is back and the copies are gone")
	compass:Destroy()
	arriving.axe = nil
	return `{#copies} {table.concat(sides, " ", 1, 8)}: {shot.note}`
end
local each = "8 00- +00 00+ -00 ++- -++ +-- --+: each from the front, the right, behind, the left; under it from above in front, above behind, below in front, below behind; from the top, with the studs of each: "
local both = sidesShown(1)
assert(both == string.gsub(each, "^8", "16") .. "Axe 1x4x1, Mug 1x1x1", both)
local second = sidesShown(2)
assert(second == `{each}Mug 1x1x1; things 2 to 2 of 2`, second)
second = sidesShown(1, "ReplicatedStorage.Models.Mug")
assert(second == string.gsub(each, "; from the top.*", ""), second)
part(models, "Pot", Vector3.new(5, 5, 5), Vector3.new(2, 1, 2))
second = sidesShown(1)
assert(second == string.gsub(string.gsub(each, "^8", "24"), "; under it from", ",") .. "Axe 1x4x1, Mug 1x1x1, Pot 2x1x2", second)
models:FindFirstChild("Pot"):Destroy()
shot = view.cameraCapture({ action = "prepare", path = "ReplicatedStorage.Models", around = 3 }, nil, "lease")
assert(shot.error == "ReplicatedStorage.Models has 2 things with visible parts, so none with the number 3", shot.error)
axe.MeshContent, axe.DoubleSided = { Uri = "axe" }, false
local shapes = looks.looks({ shape = "ReplicatedStorage.Models", first = 1 })
assert(shapes.ok and #shapes.things == 2 and shapes.next == nil, shapes.error)
local head = shapes.things[1]
assert(head.path == "ReplicatedStorage.Models.Axe" and head.parts[1].kind == "Mesh" and head.parts[1].mesh == 0 and head.bytes == 8 + 12 * 6)
local data = buffer.fromstring(head.data)
assert(buffer.readu32(data, 0) == 4 and buffer.readu32(data, 4) == 2 and buffer.readf32(data, 8 + 12) == 1 and buffer.readf32(data, 8 + 2 * 12 + 4) == 1)
assert(buffer.readu32(data, 56 + 16) == 2 and buffer.readu32(data, 56 + 20) == 3, "A face with four corners is two triangles")
assert(shapes.things[2].parts[1].kind == "Block" and shapes.things[2].bytes == 0)
axe.MeshContent = { Uri = "somebody else's" }
shapes = looks.looks({ shape = "ReplicatedStorage.Models.Axe", first = 1 })
assert(shapes.things[1].parts[1].kind == "Box" and shapes.things[1].bytes == 0, "Studio does not give its triangles")
local arch = new("Model", ReplicatedStorage, { Name = "Arch" })
new("Decal", part(arch, "Bow", Vector3.zero, BLOCK, { class = "UnionOperation", Archivable = true, UsePartColor = true }), { Transparency = 0 })
part(arch, "Foot", Vector3.new(0, 4, 0), BLOCK, { class = "UnionOperation", Archivable = true, UsePartColor = false })
shapes = looks.looks({ shape = "ReplicatedStorage.Arch", first = 1 })
local bow, foot = table.unpack(shapes.things[1].parts)
assert(shapes.unions == "Bow Foot" and foot.kind == "Union" and foot.mesh == 1 and foot.colored and bow.mesh == 0 and not bow.colored, "Unions are told as a model file")
arch:Destroy()
shapes = looks.looks({ shape = "Workspace.Map.Crate", first = 1 })
local near = shapes.things[1].parts
assert(#near == 3 and near[1].near == nil and near[3].path == "Workspace.Baseplate" and near[3].near, "What it stands on is told too")
do
	local cast = Workspace.Raycast
	function Workspace.Raycast(place, from, way, params)
		return if params.list[1] == Workspace.Terrain then { Position = Vector3.new(from.X, -1, from.Z) } else cast(place, from, way, params)
	end
	near = looks.looks({ shape = "Workspace.Map.Crate", first = 1 }).things[1].parts
	Workspace.Raycast = cast
	local ground = near[4]
	assert(ground.path == "Workspace.Terrain" and ground.kind == "Block" and ground.near and ground.at[2] + ground.size[2] / 2 == -3, "And the terrain, as high as it is there")

	local kinds = new("Folder", ReplicatedStorage, { Name = "Kinds" })
	local inner = new("Folder", kinds, { Name = "Inner" })
	new("SpecialMesh", part(inner, "Sword", Vector3.zero, BLOCK))
	part(inner, "Ramp", Vector3.zero, BLOCK, { class = "WedgePart" })
	part(kinds, "Flag", Vector3.zero, BLOCK, { class = "MeshPart", MeshContent = { Uri = "axe" }, DoubleSided = true })
	part(kinds, "Pole", Vector3.zero, BLOCK, { class = "MeshPart", MeshContent = { Uri = "axe" }, DoubleSided = false })
	part(kinds, "Ball", Vector3.zero, BLOCK, { Shape = Enum.PartType.Ball })
	part(kinds, "Ghost", Vector3.zero, BLOCK, { Transparency = 1 })
	new("Script", kinds, { Name = "Restock" })
	shapes = looks.looks({ shape = "ReplicatedStorage.Kinds", first = 1 })
	local kindsTold = {}
	for _, thing in shapes.things do
		local one = thing.parts[1] or {}
		table.insert(kindsTold, `{string.sub(thing.path, 25)} {#thing.parts} {one.kind} {one.mesh} {one.doubleSided}`)
	end
	local meant = "Inner.Sword 1 Box nil nil, Inner.Ramp 1 Wedge nil nil, Flag 1 Mesh 0 true, Pole 1 Mesh 0 nil, Ball 1 Ball nil nil"
	assert(table.concat(kindsTold, ", ") == meant and shapes.unions == nil, table.concat(kindsTold, ", "))
	kinds:Destroy()
	local nobody = looks.looks({ shape = "ReplicatedStorage.Nobody", first = 1 })
	assert(nobody.ok == false and nobody.error == "Path segment 'Nobody' not found", nobody.error)

	-- Studio takes some frames for each mesh, which are read side by side.
	local many = new("Folder", ReplicatedStorage, { Name = "Many" })
	for index = 1, 45 do
		part(many, `Stone{index}`, Vector3.zero, BLOCK, { class = "MeshPart", MeshContent = { Uri = `stone{index}` } })
	end
	local jobs, due, reading, most = {}, {}, 0, 0
	local slow = table.clone(environment)
	slow.task = {
		spawn = function(job)
			local thread = coroutine.create(job)
			jobs[thread] = true
			assert(coroutine.resume(thread))
		end,
		wait = function()
			local thread = coroutine.running()
			if jobs[thread] then
				table.insert(due, thread)
				coroutine.yield()
				return
			end
			local turn = due
			due = {}
			for _, job in turn do
				assert(coroutine.resume(job))
			end
		end,
	}
	local assets, encoding = services.AssetService, services.EncodingService
	local create, compress = assets.CreateEditableMeshAsync, encoding.CompressBuffer
	function assets.CreateEditableMeshAsync(service)
		reading += 1
		most = math.max(most, reading)
		slow.task.wait()
		slow.task.wait()
		reading -= 1
		return create(service, { Uri = "axe" })
	end
	tick = 0.01
	shapes = load("BridgeShape", slow).create(readsShapes.from).shapes({ shape = "ReplicatedStorage.Many", first = 1 })
	tick = 0
	assets.CreateEditableMeshAsync = create
	assert(shapes.ok and #shapes.things == 45 and shapes.next == nil and most == 40, `{shapes.error or #shapes.things} things, {most} read at once`)
	for _, thing in shapes.things do
		assert(thing.parts[1].kind == "Mesh" and thing.bytes == 8 + 12 * 6, `{thing.path} is told with its triangles`)
	end
	-- Three of these are all that goes into one answer.
	function encoding.CompressBuffer()
		return buffer.create(2 * 1024 * 1024)
	end
	shapes = looks.looks({ shape = "ReplicatedStorage.Many", first = 41 })
	assert(#shapes.things == 3 and shapes.next == 44, `The next answer begins with {shapes.next}`)
	shapes = looks.looks({ shape = "ReplicatedStorage.Many", first = 44 })
	assert(#shapes.things == 2 and shapes.next == nil, `The last one says that {shapes.next} is next`)
	encoding.CompressBuffer = compress
	local gone = table.clone(readsShapes.from)
	function gone.box()
		error("its parts are gone", 0)
	end
	shapes = load("BridgeShape").create(gone).shapes({ shape = "ReplicatedStorage.Many", first = 1 })
	assert(shapes.ok == false and shapes.error == "its parts are gone", shapes.error)
	many:Destroy()
end
local leaf = part(models, "Leaf", Vector3.new(5, 5, 5), Vector3.new(2, 9, 2), { Transparency = 1 })
new("Decal", leaf, { Transparency = 0, Texture = "" })
shot = view.cameraCapture({ action = "prepare", path = "ReplicatedStorage.Models" }, nil, "lease")
assert(shot.ok and string.find(shot.note, "Leaf 2x9x2", 1, true), "A decal shows on a clear part")
view.release()
leaf:Destroy()
local arena = new("Folder", ReplicatedStorage, { Name = "Arena" })
part(arena, "Floor", Vector3.new(0, 0, 0), Vector3.new(200, 2, 200))
part(arena, "Bin", Vector3.new(20, 5, 0), BLOCK)
part(arena, "Barrel", Vector3.new(40, 3, 0), BLOCK)
shot = view.cameraCapture({ action = "prepare", path = "ReplicatedStorage.Arena" }, nil, "lease")
assert(shot.ok and shot.note == nil, shot.error or shot.note)
expect(
	"a stored map",
	arena,
	"ReplicatedStorage.Arena.Bin: floats 2.0 studs above ReplicatedStorage.Arena.Floor\n"
		.. "1 of 2 things stand on or in what is below them; wide floors and loose wedges taken for the ground: 1"
)
view.release()
for _, path in { "ReplicatedStorage.Arena", "ReplicatedStorage.Arena.Bin" } do
	setDown("in a stored map", { path }, false, "ReplicatedStorage.Arena.Bin -2.0 onto ReplicatedStorage.Arena.Floor")
end
assert(#eye.children == 0, "The copy of the map is gone")
assert(hints == 6, `Each folder with something in the air says what sets it down, {hints} did`)
setDown("stored alone", { "ReplicatedStorage.Models.Axe" }, false, "ReplicatedStorage.Models.Axe is in no map that has a ground, so there is nothing to stand on")
local lost = view.cameraCapture({ action = "prepare", path = "ReplicatedStorage.Models.Bow" }, nil, "lease")
assert(lost.error == "Path segment 'Bow' not found", lost.error)

-- A stored effect gets a part to be drawn at, and is played.
local hit = new("Folder", new("Folder", ReplicatedStorage, { Name = "Fx" }), { Name = "Hit" })
emitter(hit, "Sparks", { Enabled = false, Texture = "spark", attributes = { EmitCount = 30 } })
emitter(hit, "Smoke", { Rate = 0, attributes = { EmitDelay = 0.1 } })
emitter(hit, "Dust")
arriving.spark = true
shot = view.cameraCapture({ action = "prepare", path = "ReplicatedStorage.Fx.Hit" }, nil, "lease")
assert(shot.ok and not arriving.spark, shot.error)
assert(shot.effect == "1 emitter running, about 20 particles at a time; 2 emitters waiting for a script to emit; --frames-ms 0,90,220,440,720,1100 shows the burst", shot.effect)
local holder = eye.children[1].children[1].children[2]
assert(holder.ClassName == "Part" and holder.Anchored and #holder.children == 3, "Its emitters stand at one part")
local played = view.cameraCapture({ action = "play", token = shot.token }, nil, "lease")
assert(played.ok and played.actionUnixMs == 5000)
assert(played.effect == "1 emitter running, about 20 particles at a time; 2 bursts of 46 particles, gone after 1.1 s; no EmitCount attribute on Smoke, so 16 each", played.effect)
assert(holder.children[1].emitted == 30 and holder.children[2].emitted == 0 and holder.children[3].emitted == 0)
delayed[#delayed]()
assert(holder.children[2].emitted == 16 and hit.children[1].emitted == 0, "Later, as its EmitDelay says")
assert(view.cameraCapture({ action = "restore", token = shot.token }, nil, "lease").ok and #eye.children == 0)
assert(not view.cameraCapture({ action = "play", token = shot.token }, nil, "lease").ok)
local flash = beam(gate, "Flash", core, core)
flash.Enabled, flash.attributes = false, { EmitDuration = 0.2 }
shot = view.cameraCapture({ action = "prepare", path = "Workspace.Gate.Flash" }, nil, "lease")
view.cameraCapture({ action = "play", token = shot.token }, nil, "lease")
assert(flash.Enabled, "A beam that is off is turned on")
view.release()
delayed[#delayed]()
assert(not flash.Enabled, "and is as it was afterwards")

Run.running = true
eye.CFrame = CFrame.lookAt(Vector3.new(-203, 6, 20), Vector3.new(-200, 5, 0))
expect("what flickers in view of a player", nil, (string.gsub(flickers, "Sign(.-)Board", "Board%1Sign")))
local between = part(Workspace, "Wall", Vector3.new(-203, 6, 10), Vector3.new(40, 40, 1))
expect("what flickers behind a wall", nil, "")
between.Transparency = 0.5
expect("and behind glass", nil, (string.gsub(flickers, "Sign(.-)Board", "Board%1Sign")))
between.Parent = nil
eye.CFrame = CFrame.lookAt(Vector3.new(-203, 6, -20), Vector3.new(-200, 5, 0))
expect("and what flickers on the far side", nil, "")
eye.CFrame, flush.Size = CFrame.lookAt(Vector3.new(-203, 6, 60), Vector3.new(-200, 5, 0)), Vector3.new(4, 1, 2)
expect("what flickers too far away to be seen", nil, "")
flush.Size = Vector3.new(4, 4, 2)
expect("and there as soon as it is larger", nil, (string.gsub(flickers, "Sign(.-)Board", "Board%1Sign")))
eye.CFrame = CFrame.new(0, 10, -300)
local beast = dummy("Beast", Vector3.new(0, -1.5, -240), 180)
expect("a rig of its own kind, whose box may reach lower than what is drawn", nil, "")
eye.follows = "Ann (removed)"
expect("a camera that follows somebody who is gone", nil, "the camera follows Ann (removed)")
eye.follows = nil
expect("the same one asked about", beast, "its Head is anchored")
local leg = beast:FindFirstChild("Legs")
leg.Name = "Left Leg"
expect("a character whose feet are known", nil, "Workspace.Beast: stands 1.5 studs deep in Workspace.Baseplate")
local bone = new("Bone", leg)
expect("feet that bones move away from their part", nil, "")
expect("the same when it is asked about", beast, "its Head is anchored")
bone.Parent = nil
table.remove(Workspace.children, table.find(Workspace.children, beast))
eye.CFrame = CFrame.new(1, 2, 3)
local gui = new("PlayerGui", new("Player", Players), {})
Players.LocalPlayer = Players.children[1]
Players.LocalPlayer.PlayerGui = gui
local hud = new("ScreenGui", gui, { Name = "Hud", Enabled = true, DisplayOrder = 0, ZIndexBehavior = Enum.ZIndexBehavior.Sibling })
local closed = new("ScreenGui", gui, { Name = "Closed", Enabled = false })
local topBar = new("ScreenGui", new("Folder", CoreGui), { Name = "TopBarApp", Enabled = true })
local rival = Run.RenderStepped:Connect(function()
	eye.CFrame = CFrame.new(0, 50, 0)
end)
beats, beatsPerFrame = 0, 5
local lent = view.cameraCapture({ action = "prepare", path = "Good", hideUi = true, seconds = 60, watch = true, sounds = true }, nil, "lease")
assert(lent.ok and lent.held, lent.error or "The game's camera script does not win a frame")
assert(lent.ahead, "A film knows the time of the server")
beatsPerFrame = 1
assert(eye.CFrame == CFrame.new(0, 50, 0) and eye.CameraType == Enum.CameraType.Custom, "Between frames the game has its own camera")
assert(not hud.Enabled and not closed.Enabled and not topBar.Enabled)
local drawn = frame()
assert((drawn.Position - Vector3.new(lent.from[1], lent.from[2], lent.from[3])).Magnitude < 0.01)
Workspace:FindFirstChild("Good").children[1].CFrame += Vector3.new(10, 0, 0)
for index = 2, 4 do
	Workspace:FindFirstChild("Good").children[index].CFrame += Vector3.new(10, 0, 0)
end
assert(math.abs(frame().Position.X - lent.from[1] - 10) < 0.01, "It follows what moves")
assert(view.release("lease") == 0, "A recording keeps its view when its request ends")
assert(watchedViews == 1, "A recording runs in real time")
delayed[#delayed]()
assert(watchedViews == 0, "Only as long as it lasts")
assert(frame() == CFrame.new(0, 50, 0) and hud.Enabled and not closed.Enabled and topBar.Enabled, "Put back after its time")
assert(not watched, "Nothing is watched after its time")
local told = view.cameraCapture({ action = "restore", token = lent.token, startedUnixMs = 5500 }, nil, nil)
assert(told.ok and told.lines[1].t == "Workspace.Good slides" and told.motion.from == 0.5 and told.sounds[1] == 0.5, "What was seen is told after its time")
assert(not view.cameraCapture({ action = "restore", token = lent.token }, nil, nil).ok, "And once")
do
	local tight = view.cameraCapture({ action = "prepare", lookAt = { -200, 5, -20 }, position = { -200, 5, 2 } }, nil, "lease")
	assert(string.find(tight.note, "the camera: Workspace.Board is right in front of it", 1, true), "The view counts, not the player's own camera")
end
assert(view.release("lease") == 1)
rival:Disconnect()
assert(next(bound) == nil and Run.RenderStepped.count() == 0, "Nothing stays connected")

-- What a character plays is shown on a copy without the name over its head.
do
	local figure
	local strip = load("BridgeMotion").create({ pathOf = pathOf, find = looks.find, move = function(copy)
		figure = copy
	end }).strip
	assert(not pcall(strip, Workspace:FindFirstChild("Good"), { "Workspace.Nowhere" }, Workspace, CFrame.new(), 0, 1))
	assert(figure:FindFirstChildOfClass("Humanoid").DisplayDistanceType == Enum.HumanoidDisplayDistanceType.None, "A film shows a name tag")
end

-- A screen, read from its instances.
local UDim, UDim2 = roblox.UDim, roblox.UDim2
local function object(class, parent, name, x, y, w, h, props)
	local fields = {
		Name = name, AbsolutePosition = Vector2.new(x, y - 58), AbsoluteSize = Vector2.new(w, h), AbsoluteRotation = 0, ZIndex = 1, Visible = true,
		BackgroundTransparency = 0, BackgroundColor3 = GRAY, ClipsDescendants = false, Interactable = true, AnchorPoint = Vector2.new(),
		ContentText = "", TextTransparency = 0, TextColor3 = Color3.new(1, 1, 1), TextFits = true, TextWrapped = false, TextScaled = false, TextSize = 24, TextStrokeTransparency = 1, MaxVisibleGraphemes = -1,
		TextTruncate = Enum.TextTruncate.None, TextXAlignment = Enum.TextXAlignment.Center, TextYAlignment = Enum.TextYAlignment.Center, FontFace = { Family = "" }, RichText = false,
		Image = "", ImageTransparency = 0, ImageRectSize = Vector2.new(), ScaleType = Enum.ScaleType.Stretch, IsLoaded = true, Size = UDim2.new(),
	}
	for key, value in props or {} do
		fields[key] = value
	end
	fields.Text = fields.ContentText
	fields.TextBounds = fields.TextBounds or Vector2.new(#fields.ContentText * 12, 24)
	return new(class, parent, fields)
end
local function screenTold(scope)
	local result = looks.looks({ ui = true, path = scope })
	assert(result.lines, result.problem)
	local lines = {}
	for _, line in result.lines do
		table.insert(lines, line.t)
	end
	return table.concat(lines, "\n"), result.inks
end
local panel = object("Frame", hud, "Panel", 600, 300, 600, 300)
local play = object("TextButton", panel, "Play", 800, 500, 200, 60, { ContentText = "PLAY" })
new("UICorner", play, { CornerRadius = UDim.new(0.5, 0) })
local lines, inks = screenTold()
assert(lines == "", lines)
assert(#inks == 1 and inks[1].p == "Hud.Panel.Play" and inks[1].ink[1] == 876 and inks[1].box[2] == 500 and inks[1].color[1] == 255, "The letters of PLAY are where the picture shall show them")
play.AbsolutePosition += Vector2.new(0, -4)
play.AbsoluteSize += Vector2.new(20, 6)
lines = screenTold()
assert(lines == "Hud.Panel.Play: grows from its corner, not its middle: AnchorPoint is 0,0, not 0.5,0.5", lines)

object("TextLabel", panel, "Long", 620, 320, 100, 30, { ContentText = "A name far too long for this", TextWrapped = true, TextFits = false, TextBounds = Vector2.new(96, 24), BackgroundTransparency = 1 })
object("ImageLabel", panel, "Coin", 1000, 320, 120, 60, { Image = "rbxassetid://1" })
object("ImageLabel", panel, "Gem", 1130, 320, 40, 40, { Image = "rbxassetid://404", IsLoaded = false })
object("ImageLabel", panel, "Unseen", 1130, 380, 40, 40, { Image = "rbxassetid://404", IsLoaded = false, Visible = false })
lines = screenTold()
assert(lines == [[Hud.Panel.Long: text cut off in its 100x30 box: 66 px too low
Hud.Panel.Gem: picture did not load (Failure)
Hud.Panel.Coin: picture stretched 100% too wide for its image]], lines)

lines = screenTold("Hud.Panel.Coin")
assert(lines == "Hud.Panel.Coin: picture stretched 100% too wide for its image", "Only what is asked about: " .. lines)
local long = panel:FindFirstChild("Long")
local sliding = Run.Heartbeat:Connect(function()
	long.AbsolutePosition += Vector2.new(3, 0)
end)
lines = screenTold("Hud.Panel.Long")
assert(lines == "", "What still moves is on its way: " .. lines)
sliding:Disconnect()

cutout = 46
services.GuiService.TopbarInset = { Height = 58, Min = Vector2.new(164, 0), Max = Vector2.new(1874, 58) }
object("TextLabel", hud, "Icon", 500, 600, 40, 40, { ContentText = "backpack", TextWrapped = true, TextBounds = Vector2.new(24, 48), FontFace = { Family = "rbxasset://BuilderIcons.json" } })
object("TextButton", hud, "Pause", 1834, 10, 36, 36)
object("TextButton", hud, "Menu", 100, 10, 36, 36)
lines = screenTold("Hud.Pause") .. screenTold("Hud.Menu")
assert(lines == "Hud.Menu: under Roblox's top bar buttons", "On a phone with a cutout: " .. lines)

local title = object("TextLabel", hud, "Title", 20, 200, 60, 30, { ContentText = "Welcome back" })
hud.ClipToDeviceSafeArea, hud.ScreenInsets = true, Enum.ScreenInsets.CoreUISafeInsets
assert(screenTold("Hud.Title") == "Hud.Title: 22 px off the left of the screen", "A phone draws no letters beside its cutout: " .. screenTold("Hud.Title"))
title.Visible = false
local shop = new("ScreenGui", gui, { Name = "Shop", Enabled = true })
local window = object("CanvasGroup", object("Frame", shop, "Root", 0, 0, 900, 600, { BackgroundTransparency = 1 }), "Win", 100, 100, 300, 200, { GroupTransparency = 1 })
assert(table.concat(looks.closed(shop), ",") == "Root.Win.GroupTransparency=0", looks.closed(shop)[1])
window.GroupTransparency = 0
assert(looks.closed(shop) == nil, "An open window shows")
local scale = new("UIScale", window, { Scale = 0 })
local closed, itself = looks.closed(shop, window)
assert(table.concat(closed, ",") == "Root.Win.UIScale.Scale=1" and itself, "A window shrunk to nothing is closed: " .. table.concat(closed, ","))
scale.Scale = 1
assert(looks.closed(shop, window) == nil, "An open window shows in an open screen")

local players = object("Frame", new("ScreenGui", CoreGui, { Name = "PlayerList", Enabled = true }), "Children", 1600, 62, 300, 260, { BackgroundTransparency = 1 })
object("Frame", players, "Body", 1600, 80, 300, 40, { BackgroundTransparency = 0.3 })
object("TextButton", hud, "Map", 1700, 60, 60, 30)
object("TextButton", hud, "Bag", 1700, 90, 60, 30)
assert(screenTold("Hud.Map") == "Hud.Map: under Roblox's player list", screenTold("Hud.Map"))
local bag = object("Frame", new("ScreenGui", CoreGui, { Name = "RobloxGui", Enabled = true }), "Backpack", 0, 0, 1920, 1080, { BackgroundTransparency = 1 })
local slots = object("Frame", bag, "Hotbar", 660, 1010, 600, 60, { BackgroundTransparency = 1 })
for index = 1, 3 do
	object("TextButton", slots, tostring(index), 590 + 70 * index, 1010, 60, 60, { BackgroundTransparency = 0.5, Visible = index < 3 })
end
object("TextButton", hud, "Sprint", 700, 1000, 90, 40)
object("TextButton", hud, "Crouch", 850, 1000, 90, 40)
assert(screenTold("Hud.Sprint") == "Hud.Sprint: under Roblox's tool slots", screenTold("Hud.Sprint"))
assert(screenTold("Hud.Crouch") == "", screenTold("Hud.Crouch"))
bag.Visible = false
assert(screenTold("Hud.Sprint") == "", screenTold("Hud.Sprint"))

-- A picture the plugin takes shows a preview, crosses the bridge in pieces and
-- is let go of.
local released = 0
local preview = { Parent = services.CoreGui }
services.CaptureService = {
	CaptureScreenshot = function(_, taken)
		assert(preview.Parent == gui)
		taken("rbxtemp://7")
	end,
}
services.AssetService = {
	CreateEditableImageAsync = function(_, content)
		assert(content == "rbxtemp://7")
		return {
			Size = Vector2.new(2, 1),
			ReadPixelsBuffer = function()
				return buffer.fromstring("RGBArgba")
			end,
			Destroy = function()
				released += 1
			end,
		}
	end,
}
-- A picture taken while the light fades, or from inside a wall, says so.
local Lighting = services.Lighting
Lighting.Changed, Lighting.ChildAdded = signal(), signal()
local near = {}
function Workspace:GetPartBoundsInRadius()
	return near
end
looks.watchLight()
local tint = new("ColorCorrectionEffect", nil, { Changed = signal() })
Lighting.ChildAdded.fire(tint)
local function saidOfView()
	local told = {}
	for _, line in looks.looks({ world = true }).world do
		if string.find(line.t, "^the ") then
			table.insert(told, line.t)
		end
	end
	return table.concat(told, "|")
end
local function passes(seconds, change)
	for _ = 1, seconds * 60 do
		now += 1 / 60
		if change then
			change()
		end
	end
end
Lighting.Changed.fire("Brightness")
assert(saidOfView() == "", "What is set once is settled")
passes(1, function()
	Lighting.ClockTime += 0.001
	Lighting.Changed.fire("ClockTime")
end)
assert(saidOfView() == "", "A day goes by all the time")
passes(1, function()
	Lighting.ClockTime += 0.01
	for _, name in { "ClockTime", "Ambient", "Name" } do
		Lighting.Changed.fire(name)
	end
	tint.Changed.fire("Brightness")
end)
local fading = "the light: Ambient, ClockTime, ColorCorrectionEffect.Brightness still changing, so take the picture again once it has settled"
assert(saidOfView() == fading, saidOfView())
passes(1)
near = { part(Workspace, "Glass", eye.CFrame.Position, Vector3.one, { Transparency = 0.8 }), part(Workspace, "Wall", eye.CFrame.Position, Vector3.one) }
assert(string.find(saidOfView(), "^the camera: it is inside [%w%.]*Wall$"), saidOfView())
near[1].Parent, near[2].Parent = nil, nil
-- What stops players on the server and not on their screens.
near = {
	part(Workspace, "Bed", Vector3.new(4, 2, 0), Vector3.new(6, 3, 8), { CanCollide = false }),
	part(Workspace, "Sofa", Vector3.new(9, 2, 0), Vector3.new(6, 3, 2)),
	part(Workspace, "Cable", Vector3.new(2, 2, 0), Vector3.new(0.2, 0.2, 8), { CanCollide = false }),
	part(Workspace, "Steam", Vector3.new(1, 2, 0), Vector3.new(4, 4, 4), { CanCollide = false, Transparency = 0.8 }),
}
local soft = looks.looks({ world = true }).soft
assert(#soft == 1 and soft[1][1] == 4 and soft[1][4] == "Workspace.Bed", "One can be walked through")
assert(#looks.looks({ soft = soft }).solid == 0, "It is the same here")
near[1].CanCollide = true
assert(looks.looks({ soft = { { 4, 2, 9, "Elsewhere" }, soft[1] } }).solid[1] == 2, "The server has it solid")
for _, one in near do
	one.Parent = nil
end
near = {}

services.StudioService = {}
services.EncodingService = {
	CompressBuffer = function(_, pixels)
		return pixels
	end,
	Base64Encode = function(_, packed)
		return packed
	end,
}
environment.Enum = setmetatable({ CompressionAlgorithm = {} }, { __index = Enum })
local picture = load("BridgePicture").create(load("BridgeChunking"), {
	preview = function(token)
		return if token == "one" then preview else nil
	end,
	move = function(screen, parent)
		screen.Parent = parent
	end,
})
local taken = picture.takePicture({ preview = "one" })
assert(preview.Parent == services.CoreGui)
local pieces, start, total = {}, 1, nil
repeat
	local piece = picture.readPicture({ content = taken.content, chunkStart = start, maxLen = 5 })
	table.insert(pieces, piece.chunk)
	start, total = piece.nextStart, piece.total
until start > total
assert(taken.ok and table.concat(pieces) == "2 1\nRGBArgba" and #pieces == 3 and released == 1)
assert(picture.readPicture({ chunkStart = 2, maxLen = 5 }).total == 0, "Nothing is kept after the last piece")
services.StudioService.ActiveScript = { Name = "Main" }
local hidden, why = pcall(picture.readPicture, { content = taken.content, chunkStart = 1, maxLen = 5 })
assert(not hidden and string.find(why, "the script Main in front"), "A view behind a script draws no world")

print("looks workloads passed")
