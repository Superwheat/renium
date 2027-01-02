local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")

local Vector3, CFrame = roblox.Vector3, roblox.CFrame

local Fake = {}
function Fake.__index(self, key)
	return Fake[key] or key ~= "Parent" and Fake.FindFirstChild(self, key) or nil
end
local KINDS = {
	Part = { "BasePart", "PVInstance" },
	Seat = { "Part", "BasePart", "PVInstance" },
	Model = { "PVInstance" },
	StringValue = { "ValueBase" },
}
local function new(class, parent, props, attributes)
	local instance = setmetatable({ ClassName = class, Name = class, children = {}, attributes = attributes or {}, tags = {} }, Fake) :: any
	if class == "Part" or class == "Seat" then
		instance.Transparency, instance.LocalTransparencyModifier = 0, 0
	end
	for key, value in props or {} do
		instance[key] = value
	end
	instance:put(parent)
	return instance
end
function Fake:put(parent)
	if self.Parent == parent then
		return
	elseif self.Parent then
		table.remove(self.Parent.children, table.find(self.Parent.children, self))
	end
	self.Parent = parent
	if parent then
		table.insert(parent.children, self)
	end
end
function Fake:IsA(class)
	return self.ClassName == class or table.find(KINDS[self.ClassName] or {}, class) ~= nil
end
function Fake:GetChildren()
	return table.clone(self.children)
end
function Fake:GetDescendants()
	local found = {}
	for _, child in self.children do
		table.insert(found, child)
		local inner = child:GetDescendants()
		table.move(inner, 1, #inner, #found + 1, found)
	end
	return found
end
function Fake:QueryDescendants(selector)
	local found = {}
	for _, descendant in self:GetDescendants() do
		for class in string.gmatch(selector, "%a+") do
			if descendant:IsA(class) then
				table.insert(found, descendant)
				break
			end
		end
	end
	return found
end
function Fake:FindFirstChild(name)
	for _, child in self.children do
		if child.Name == name then
			return child
		end
	end
	return nil
end
function Fake:FindFirstChildWhichIsA(class)
	return self:QueryDescendants(class)[1]
end
function Fake:FindFirstChildOfClass()
	return self.humanoid
end
function Fake:FindFirstAncestorWhichIsA(class)
	local over = self.Parent
	while over and not over:IsA(class) do
		over = over.Parent
	end
	return over
end
function Fake:IsDescendantOf(other)
	local over = self.Parent
	while over and over ~= other do
		over = over.Parent
	end
	return over ~= nil
end
function Fake:GetFullName()
	return if self.Parent then `{self.Parent:GetFullName()}.{self.Name}` else self.Name
end
function Fake:GetAttribute(name)
	return self.attributes[name]
end
function Fake:GetAttributes()
	return self.attributes
end
function Fake:GetTags()
	return self.tags
end
function Fake:GetPivot()
	local root = if self:IsA("BasePart") then self else self:FindFirstChildWhichIsA("BasePart")
	return if root then root.CFrame else self.CFrame
end
function Fake:PivotTo(pivot)
	local own = self:GetPivot()
	for _, part in self:QueryDescendants("BasePart") do
		part.CFrame = pivot * own:ToObjectSpace(part.CFrame)
		part.Position = part.CFrame.Position
	end
end

local workspace = new("Model", nil, { Name = "Workspace", StreamingEnabled = true, CurrentCamera = { CFrame = CFrame.new(0, 5, 0) } })
function workspace.Raycast(_, from)
	return { Position = Vector3.new(from.X, 0, from.Z), Distance = from.Y }
end
local ReplicatedStorage = new("Folder", nil, { Name = "ReplicatedStorage" })
local clock, jobs = 0, {}
local function signal()
	return { Connect = function(_, job)
		local own = { job = job }
		table.insert(jobs, own)
		return { Disconnect = function()
			table.remove(jobs, table.find(jobs, own))
		end }
	end }
end
local asked = 0
local running, player = false, { RequestStreamAroundAsync = function() asked += 1 end }
local RunService = {
	IsRunning = function()
		return running
	end,
	IsClient = function()
		return running
	end,
	RenderStepped = signal(),
	Heartbeat = signal(),
}
local world = {}
local function filter()
	return { AddToFilter = function() end }
end
local environment
local function load(name)
	return luau.load(fs.readFile(`tools/plugin_ws_bridge/{name}.module.luau`), { debugName = name, environment = environment })()
end
environment = {
	game = { GetService = function(_, name)
		return if name == "RunService" then RunService elseif name == "Players" then { LocalPlayer = player } elseif name == "ReplicatedStorage" then ReplicatedStorage else new("Folder")
	end },
	workspace = workspace,
	require = load,
	typeof = function(value)
		return if type(value) == "table" and value.children then "Instance" else typeof(value)
	end,
	script = { Parent = { BridgeWhich = "BridgeWhich" } },
	Vector3 = Vector3,
	CFrame = CFrame,
	RaycastParams = { new = filter },
	OverlapParams = { new = filter },
	os = { clock = function()
		return clock
	end },
	task = { wait = function()
		clock += 1 / 60
		if world.step then
			world.step()
		end
		for _, own in table.clone(jobs) do
			own.job()
		end
	end },
}
local Which = load("BridgeWhich")

local house = new("Folder", workspace, { Name = "House" })
local function room(name, x, attributes, parent)
	local model = new("Model", parent or house, { Name = name, CFrame = CFrame.new(x, 6, 1) }, attributes)
	for index = 1, 4 do
		new("Part", model, { Name = "Wall", CFrame = CFrame.new(x, 6, index) })
	end
	return model
end
local office = room("Room", 20, { Kind = "office", Floor = 1 })
local hall = room("Room", 60, { Kind = "hall", Floor = 1 })
local far = room("Room", 400, { Kind = "office", Floor = 2 })
local lab = room("Room", 200, { Kind = "Big Lab", Floor = 2 })
table.insert(lab.tags, "Danger")
room("Sink", 201, { Kind = "Big Lab" }, lab)
new("Seat", hall, { Name = "Bench", Transparency = 0.5, CFrame = CFrame.new(60, 6, 5) })
new("StringValue", hall, { Name = "Style", Value = "old" })

local function at(path)
	local found = workspace:FindFirstChild(path)
	return if found then { found } else nil, `no {path}`
end
local function names(text)
	local found, problem = Which.things(text, at)
	local list = {}
	for index, thing in found or {} do
		list[index] = if thing == office then "office" elseif thing == hall then "hall" elseif thing == far then "far" elseif thing == lab then "lab" else thing.Name
	end
	table.sort(list)
	return table.concat(list, " "), problem
end
for text, expected in {
	["@Kind=office"] = "far office",
	["@Kind=OFFICE @Floor=2"] = "far",
	["Kind=office Floor<2"] = "office",
	['@Kind="big lab"'] = "lab",
	["@Kind=*lab"] = "lab",
	["@Kind!=office"] = "hall lab",
	["tag:Danger"] = "lab",
	["is:Seat"] = "Bench",
	["name:Sink"] = "Sink",
	["name:Bench Transparency>0.4"] = "Bench",
	["name:Style Value=old"] = "hall",
	["Style=old"] = "hall",
	["House @Floor>=2"] = "far lab",
} do
	local list, problem = names(text)
	assert(list == expected, `{text}: {list}, {problem}`)
end
for text, expected in {
	["@Kind=attic"] = "nothing in Workspace has @Kind=attic; Kind is Big Lab (2), office (2), hall (1)",
	["@Type=lab"] = "nothing in Workspace has @Type=lab; the attributes there: Kind (5), Floor (4)",
	["@Floor<1"] = "nothing in Workspace has @Floor<1; Floor is 1 (2), 2 (2)",
	["@Floor>2"] = "nothing in Workspace has @Floor>2; Floor is 1 (2), 2 (2)",
	["tag:Dangr"] = "nothing in Workspace has tag:Dangr; the tags there: Danger (1)",
	["@Kind=office tag:Danger"] = "nothing in Workspace has @Kind=office and tag:Danger at once; @Kind=office alone: 2, tag:Danger alone: 1",
	["Barn @Floor=2"] = "no Barn",
} do
	local list, problem = names(text)
	assert(list == "" and problem == expected, `{text}: {list}, {problem}`)
end
assert(select("#", Which.things("House.Room", at)) == 2 and Which.things("House.Room", at) == nil, "a path tells no trait")
local spare = room("Attic", 0, { Kind = "attic" }, ReplicatedStorage)
local _, stored = names("@Kind=attic")
assert(string.find(stored, "%. ReplicatedStorage%.Attic has, which is not in the world$"), stored)
spare:put(nil)

-- A test: the client gets a room when its player is near, piece by piece.
local Visit = load("BridgeVisit")
local visit = Visit.create({ all = function(path)
	return Which.things(path, at)
end })
local function eyesFor(thing)
	return thing:GetPivot().Position + Vector3.new(0, 5, 8)
end
local function bring(path, number, spots, lacks)
	local undo = {}
	local ok, target, notes, model = pcall(visit.bring, { path = path, visit = number, spots = spots, lacks = lacks }, undo, eyesFor)
	return if ok then target else nil, if ok then table.concat(notes, "; ") else target, model, function()
		for index = #undo, 1, -1 do
			undo[index]()
		end
	end
end
local target, note = bring("@Kind=office", 1)
assert(target == office and note == "number 1 of 2 by distance from the camera", note)
assert(bring("@Kind=office", 2) == far, "the same again is the next one")
target, note = bring("@Kind=office", 3)
assert(target == nil and note == "there are only 2 of @Kind=office, and this is asked for as number 3", note)

running = true
local character = new("Model", workspace, { Name = "Ann" })
local root = new("Part", character, { Name = "HumanoidRootPart", Size = Vector3.new(2, 2, 1), CFrame = CFrame.new(0, 3, 0), Position = Vector3.new(0, 3, 0) })
local humanoid = { Health = 100, HipHeight = 2, RootPart = root }
character.humanoid, player.Character = humanoid, character
local function spotOf(thing)
	local position = thing:GetPivot().Position
	return { position.X, position.Y, position.Z, #thing:QueryDescendants("BasePart") + if thing:IsA("BasePart") then 1 else 0 }
end
local spots = { spotOf(far), spotOf(lab) }
local kept = lab:GetChildren()
lab:put(nil)
for _, piece in kept do
	piece:put(nil)
end
local arrived
function world.step()
	local near = math.abs(root.CFrame.Position.X - 200) < 40
	arrived = if near then arrived or clock else nil
	lab:put(if near and clock - arrived > 0.5 then house else nil)
	for index, piece in kept do
		piece:put(if near and clock - arrived > 0.5 + index / 10 then lab else nil)
	end
end
local home = root.CFrame.Position
local since = clock
local model, giveBack
target, note, model, giveBack = bring("@Floor=2", 1, spots)
assert(target == lab and note == "number 1 of 2 by distance from the player" and model ~= nil, note)
assert(#lab:QueryDescendants("BasePart") == 8 and clock - since < 3, `all of it is there after {clock - since} s`)
assert(math.abs(root.CFrame.Position.Y - 3) < 0.1 and root.LocalTransparencyModifier == 1, "the player stands on the floor there, out of sight")
giveBack()
assert(root.CFrame.Position == home and root.LocalTransparencyModifier == 0 and #jobs == 0, "and is back afterwards")

target, note = bring("@Kind=attic", 1, nil, "nothing in Workspace has @Kind=attic")
assert(target == nil and note == "nothing in Workspace has @Kind=attic", note)

table.remove(kept):put(nil)
since = clock
target, note, _, giveBack = bring("@Floor=2", 1, spots)
giveBack()
assert(target == lab and string.find(note, "only 4 of its 8 parts came to this client", 1, true) or string.find(note, "of its 8 parts", 1, true), note)

local step = world.step
function world.step()
	step()
	if root.CFrame.Position.X > 100 and clock - since > 8 then
		character:PivotTo(CFrame.new(home))
	end
end
since, asked = clock - 8, 0
target, note, _, giveBack = bring("@Kind=hall", 1, { spotOf(hall) })
giveBack()
assert(target == hall and note == "", note)
assert(asked == 1, `what is there already is asked for once, not {asked} times`)
target, note, _, giveBack = bring("name:Bench", 1, { spotOf(hall.Bench) })
giveBack()
assert(target == hall.Bench and note == "", `a part is all of itself: {note}`)
target, note, _, giveBack = bring("@Floor=2 @Kind=office", 1, { spotOf(far) })
assert(string.find(note, "the game moved the player away from there, to 0, 3, 0", 1, true), note)
giveBack()

world.step = nil
lab:put(nil)
target, note, _, giveBack = bring("@Kind=*lab", 1, { spots[2] })
assert(target == nil and string.find(note, "the server has it at 200, 6, ", 1, true), note)
giveBack()
humanoid.Health = 0
target, note = bring("@Kind=hall", 1)
assert(target == hall and string.find(note, "the player has no living character now", 1, true), note)

-- A room of 40 by 24 studs with a door, a pillar in front of one corner.
local size = Vector3.new(40, 12, 24)
local solids = {
	{ Vector3.new(0, -5.5, 0), Vector3.new(40, 1, 24) }, { Vector3.new(0, 5.5, 0), Vector3.new(40, 1, 24) },
	{ Vector3.new(-19.5, 0, 0), Vector3.new(1, 12, 24) }, { Vector3.new(19.5, 0, 4), Vector3.new(1, 12, 16) },
	{ Vector3.new(0, 0, -11.5), Vector3.new(40, 12, 1) }, { Vector3.new(0, 0, 11.5), Vector3.new(40, 12, 1) },
}
function workspace.GetPartBoundsInBox(_, box, room)
	local found = {}
	for _, solid in solids do
		local apart = (box.Position - solid[1]):Abs() - (solid[2] + room) / 2
		if math.max(apart.X, apart.Y, apart.Z) < 0 then
			table.insert(found, { Transparency = 0 })
		end
	end
	return found
end
function workspace.Raycast(_, from, way)
	local nearest = nil
	for _, solid in solids do
		local start, half = from - solid[1], solid[2] / 2
		local enter, leave = 0, 1
		for _, axis in { "X", "Y", "Z" } do
			local a, b, c = (start :: any)[axis], (way :: any)[axis], (half :: any)[axis]
			if math.abs(b) < 1e-9 then
				enter = if math.abs(a) >= c then 2 else enter
			else
				local one, two = (-c - a) / b, (c - a) / b
				enter, leave = math.max(enter, math.min(one, two)), math.min(leave, math.max(one, two))
			end
		end
		if enter > 0 and enter < leave and (nearest == nil or enter < nearest) then
			nearest = enter
		end
	end
	return if nearest then { Distance = nearest * way.Magnitude, Instance = { Transparency = 0 } } else nil
end
local view = Visit.inside(CFrame.new(), size, {}, nil, 1.5)
assert(view and view.isRoom and math.abs(view.position.Y) < 0.01 and view.feet.Y == -5, "at the height of a player's eyes")
assert(math.abs(view.position.X) > 12 and view.at.X * view.position.X < 0, "from one end along the room")
assert(Visit.inside(CFrame.new(), Vector3.new(40, 5, 24), {}, nil, 1.5) == nil, "nobody stands in a chest")
local walls = table.clone(solids)
for x = -10, 10, 10 do
	table.insert(solids, { Vector3.new(x, 0, 0), Vector3.new(1, 12, 24) })
end
table.insert(solids, { Vector3.new(0, 0, 0), Vector3.new(40, 12, 1) })
view = Visit.inside(CFrame.new(), size, {}, nil, 1.5)
assert(view and not view.isRoom, "a house of eight rooms is not one")
solids = { walls[1] }
assert(Visit.inside(CFrame.new(), size, {}, nil, 1.5) == nil, "a lawn is no room")

-- Nobody stands where there is no floor, however high the walls are.
do
	solids = {
		{ Vector3.new(-19.5, 0, 0), Vector3.new(1, 24, 24) }, { Vector3.new(19.5, 0, 0), Vector3.new(1, 24, 24) },
		{ Vector3.new(0, 0, -11.5), Vector3.new(40, 24, 1) }, { Vector3.new(0, 0, 11.5), Vector3.new(40, 24, 1) },
	}
	local tall = Vector3.new(40, 24, 24)
	assert(Visit.inside(CFrame.new(), tall, {}, nil, 1.5) == nil, "a shaft without a floor")
	table.insert(solids, { Vector3.new(0, -11.5, 0), Vector3.new(40, 1, 24) })
	assert(Visit.inside(CFrame.new(), tall, {}, nil, 1.5).feet.Y == -11, "the same with one")
end
print("Visits: things by what they are, a player brought to them and back, and a room seen from inside")
