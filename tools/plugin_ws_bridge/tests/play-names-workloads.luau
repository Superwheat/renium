local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")
local serde = require("@lune/serde")

local Vector3, CFrame, Enum = roblox.Vector3, roblox.CFrame, roblox.Enum
local SOURCE = fs.readFile("tools/plugin_ws_bridge/BridgePlayNames.module.luau")
local UNITS = fs.readFile("tools/plugin_ws_bridge/BridgeUnits.module.luau")
local FRAME = 1 / 60
local SUPER = {
	Part = "BasePart",
	SpawnLocation = "BasePart",
	HingeConstraint = "Constraint",
	BasePart = "PVInstance",
	Model = "PVInstance",
	Workspace = "Model",
	IntValue = "ValueBase",
	Script = "LuaSourceContainer",
	ModuleScript = "LuaSourceContainer",
}
local EVENTS = {
	"ChildAdded", "ChildRemoved", "AttributeChanged", "HealthChanged", "Died", "Touched", "Changed", "CharacterAdded",
	"OnServerEvent", "DescendantAdded", "DescendantRemoving", "AnimationPlayed", "Stopped", "Triggered",
}

local NOW = 1_800_000_000_000
local clock, waiting, onFrame, onHeartbeat
local world

local function resume(thread, ...)
	local ok, problem = coroutine.resume(thread, ...)
	assert(ok, problem)
end
local task = {
	wait = function(seconds)
		local at = clock + math.max(seconds or 0, FRAME)
		table.insert(waiting, { at = at, thread = coroutine.running() })
		local from = clock
		coroutine.yield()
		return clock - from
	end,
	spawn = function(callback, ...)
		local thread = coroutine.create(callback)
		resume(thread, ...)
		return thread
	end,
	defer = function(callback)
		table.insert(waiting, { at = clock, thread = coroutine.create(callback) })
	end,
}
local function during(callback)
	local result = nil
	task.spawn(function()
		result = table.pack(pcall(callback))
	end)
	while result == nil do
		clock += FRAME
		if onFrame then
			onFrame()
		end
		for _, handler in table.clone(onHeartbeat) do
			handler(FRAME)
		end
		local due = waiting
		waiting = {}
		for _, entry in due do
			if entry.at <= clock + 1e-6 then
				resume(entry.thread)
			else
				table.insert(waiting, entry)
			end
		end
	end
	return table.unpack(result, 1, result.n)
end

local Fake = {}
local function new(class, parent, props)
	local fields = { ClassName = class, Name = class, Source = "" }
	local instance = setmetatable({ fields = fields, children = {}, attributes = {}, signals = {} }, Fake)
	for _, event in EVENTS do
		local handlers = {}
		instance.signals[event] = handlers
		fields[event] = {
			Connect = function(_, handler)
				table.insert(handlers, handler)
				return {
					Disconnect = function()
						table.remove(handlers, table.find(handlers, handler))
					end,
				}
			end,
		}
	end
	if class == "Humanoid" then
		fields.MoveDirection, fields.WalkToPoint, fields.WalkSpeed = Vector3.zero, Vector3.zero, 16
		fields.GetState = function() return { Name = "Running" } end
	end
	for key, value in props or {} do
		fields[key] = value
	end
	instance.Parent = parent
	return instance
end
local function fire(instance, event, ...)
	for _, handler in table.clone(rawget(instance, "signals")[event]) do
		task.spawn(handler, ...)
	end
end
Fake.__index = function(instance, key)
	local value = rawget(instance, "fields")[key]
	if value == nil then
		value = Fake[key]
	end
	if value == nil and key == "Value" then
		error(`Value is not a valid member of {instance.ClassName} "{instance.Name}"`)
	end
	return value
end
Fake.__newindex = function(instance, key, value)
	local fields = rawget(instance, "fields")
	local old = fields[key]
	fields[key] = value
	if key == "Parent" then
		if old then
			table.remove(rawget(old, "children"), table.find(rawget(old, "children"), instance))
			fire(old, "ChildRemoved", instance)
			fire(old, "DescendantRemoving", instance)
		end
		if value then
			table.insert(rawget(value, "children"), instance)
			fire(value, "ChildAdded", instance)
			fire(value, "DescendantAdded", instance)
			for _, item in instance:GetDescendants() do
				fire(value, "DescendantAdded", item)
			end
		end
	elseif key == "Health" then
		fire(instance, "HealthChanged", value)
		if value <= 0 then
			fire(instance, "Died")
		end
	elseif key == "Value" then
		fire(instance, "Changed", value)
	end
end
function Fake:IsA(class)
	local current = self.ClassName
	while current and current ~= class do
		current = SUPER[current]
	end
	return current ~= nil
end
function Fake:GetChildren()
	return table.clone(rawget(self, "children"))
end
function Fake:GetDescendants()
	local found = {}
	for _, child in self:GetChildren() do
		table.insert(found, child)
		table.move(child:GetDescendants(), 1, 1e4, #found + 1, found)
	end
	return found
end
function Fake:QueryDescendants(class)
	local found = {}
	for _, item in self:GetDescendants() do
		if item:IsA(class) then
			table.insert(found, item)
		end
	end
	return found
end
function Fake:FindFirstChild(name)
	for _, child in self:GetChildren() do
		if child.Name == name then
			return child
		end
	end
	return nil
end
Fake.WaitForChild = Fake.FindFirstChild
function Fake:FindFirstChildWhichIsA(class)
	return self:QueryDescendants(class)[1]
end
function Fake:FindFirstChildOfClass(class)
	for _, child in self:GetChildren() do
		if child.ClassName == class then
			return child
		end
	end
	return nil
end
function Fake:IsDescendantOf(ancestor)
	local parent = self.Parent
	while parent and parent ~= ancestor do
		parent = parent.Parent
	end
	return parent == ancestor
end
function Fake:FindFirstAncestorWhichIsA(class)
	local parent = self.Parent
	while parent and not parent:IsA(class) do
		parent = parent.Parent
	end
	return parent
end
function Fake:FindFirstAncestor(name)
	local parent = self.Parent
	while parent and parent.Name ~= name do
		parent = parent.Parent
	end
	return parent
end
function Fake:GetFullName()
	return if self.Parent and self.Parent.Parent then `{self.Parent:GetFullName()}.{self.Name}` else self.Name
end
function Fake:GetAttributes()
	return table.clone(rawget(self, "attributes"))
end
function Fake:GetAttribute(name)
	return rawget(self, "attributes")[name]
end
function Fake:SetAttribute(name, value)
	rawget(self, "attributes")[name] = value
	fire(self, "AttributeChanged", name)
end
function Fake:Clone()
	local fields = table.clone(rawget(self, "fields"))
	fields.Parent = nil
	local copy = new(self.ClassName, nil, fields)
	for _, child in self:GetChildren() do
		child:Clone().Parent = copy
	end
	local humanoid = copy:FindFirstChildOfClass("Humanoid")
	if humanoid then
		humanoid.RootPart = copy:FindFirstChild("HumanoidRootPart")
	end
	return copy
end
function Fake:Destroy()
	self.Parent = nil
end
function Fake:GetPivot()
	local root = self:FindFirstChild("HumanoidRootPart")
	return if root then root.CFrame else CFrame.new()
end
function Fake:PivotTo(place)
	local root = self:FindFirstChild("HumanoidRootPart")
	root.CFrame, root.Position = place, place.Position
end
function Fake:GetBoundingBox()
	return self.CFrame, self.Size
end

local function part(parent, name, position, size, props)
	local made = new("Part", parent, { Name = name, CFrame = CFrame.new(position), Position = position, Size = size, CanCollide = true })
	for key, value in props or {} do
		made[key] = value
	end
	return made
end

local function load(module)
	return module.loaded()
end
local function studio(role)
	clock, waiting, onFrame, onHeartbeat = 0, {}, nil, {}
	local game = new("DataModel")
	world = { game = game, services = {}, stored = {} }
	for _, name in {
		"Workspace", "Players", "ReplicatedStorage", "ReplicatedFirst", "ServerScriptService", "ServerStorage",
		"StarterPlayer", "StarterGui", "StarterPack", "Lighting",
	} do
		world.services[name] = new(name, game)
		world[name] = world.services[name]
	end
	world.Workspace.StreamingEnabled, world.Workspace.FallenPartsDestroyHeight = false, -500
	world.Workspace.Raycast = function(_, from, direction, cast)
		local best = nil
		for _, item in world.Workspace:GetDescendants() do
			if not item:IsA("BasePart") or (cast.RespectCanCollide and not item.CanCollide) then
				continue
			end
			local listed = false
			for _, listedItem in cast.FilterDescendantsInstances do
				listed = listed or item == listedItem or item:IsDescendantOf(listedItem)
			end
			local top = item.Position.Y + item.Size.Y / 2
			local across = item.Position - from
			if
				listed == (cast.FilterType == Enum.RaycastFilterType.Include)
				and math.abs(across.X) <= item.Size.X / 2
				and math.abs(across.Z) <= item.Size.Z / 2
				and top <= from.Y
				and top >= from.Y + direction.Y
				and (best == nil or top > best.Position.Y)
			then
				best = { Instance = item, Position = Vector3.new(from.X, top, from.Z) }
			end
		end
		return best
	end
	world.Workspace.Spherecast = function(self, from, _, direction, cast)
		return self:Raycast(from, direction, cast)
	end
	world.Workspace.GetPartBoundsInRadius = function(_, point)
		local found = {}
		for _, item in world.Workspace:GetDescendants() do
			local away = if item:IsA("BasePart") and item.CanCollide then item.Position - point else nil
			if away and math.abs(away.X) < item.Size.X / 2 and math.abs(away.Y) < item.Size.Y / 2 and math.abs(away.Z) < item.Size.Z / 2 then
				table.insert(found, item)
			end
		end
		return found
	end
	world.Players.GetPlayerFromCharacter = function(self, model)
		for _, player in self:GetPlayers() do
			if player.Character == model then
				return player
			end
		end
		return nil
	end
	world.Players.CharacterAutoLoads, world.Players.RespawnTime = true, 5
	world.Players.GetPlayers = function(self)
		local list = {}
		for _, child in self:GetChildren() do
			table.insert(list, 1, child)
		end
		return list
	end
	world.services.RunService = {
		IsServer = function() return role ~= "client" end,
		IsRunning = function() return role ~= "edit" end,
		IsClient = function() return role == "client" end,
		Heartbeat = {
			Wait = function() return task.wait() end,
			Connect = function(_, handler)
				table.insert(onHeartbeat, handler)
				return { Disconnect = function() table.remove(onHeartbeat, table.find(onHeartbeat, handler)) end }
			end,
		},
	}
	world.services.AnimationClipProvider = {
		GetAnimationClipAsync = function(_, id) return world.clips[id] or error("not found") end,
	}
	world.services.HttpService = {
		JSONEncode = function(_, value) return serde.encode("json", value) end,
		JSONDecode = function(_, value) return serde.decode("json", value) end,
	}
	local function store(...)
		local place = table.concat({ ... }, "/")
		return {
			GetAsync = function(_, key)
				task.wait(0.1)
				local value = world.stored[`{place}/{key}`]
				if value == nil then
					return
				end
				return value
			end,
		}
	end
	local function pages(list)
		return { IsFinished = true, GetCurrentPage = function() return list end }
	end
	-- Every version of a live key, the newest last.
	local function liveStore(name)
		local keys = world.live[name]
		local function told(version)
			if version then
				return version.value, {
					Version = version.id,
					UpdatedTime = version.at,
					GetUserIds = function() return { 7 } end,
					GetMetadata = function() return {} end,
				}
			end
			return nil
		end
		local function newest(key, at)
			local versions = keys[key] or {}
			for index = #versions, 1, -1 do
				if versions[index].at <= (at or math.huge) then
					return versions[index]
				end
			end
			return nil
		end
		return {
			ListKeysAsync = function()
				local list = {}
				for key in keys or error("404: DataStoreNotFound") do
					table.insert(list, { KeyName = key })
				end
				return pages(list)
			end,
			GetAsync = function(_, key) return told(newest(key)) end,
			ListVersionsAsync = function(_, key)
				local list = {}
				for index = #keys[key], math.max(#keys[key] - 1, 1), -1 do
					table.insert(list, { Version = keys[key][index].id })
				end
				return pages(list)
			end,
			GetVersionAsync = function(_, key, id)
				for _, version in keys[key] do
					if version.id == id then
						return told(version)
					end
				end
				return nil
			end,
			GetVersionAtTimeAsync = function(_, key, at) return told(newest(key, at)) end,
			UpdateAsync = function(_, key, change)
				if world.meanwhile then
					world.meanwhile()
				end
				local value = change(told(newest(key)))
				if value ~= nil then
					table.insert(keys[key], { id = `v{#keys[key] + 1}`, at = NOW, value = value })
				end
			end,
		}
	end
	world.services.DataStoreService = {
		ListDataStoresAsync = function()
			local list = {}
			for name in world.live do
				table.insert(list, { DataStoreName = name })
			end
			return pages(list)
		end,
		GetDataStore = function(_, name, scope, options)
			return if options then liveStore(name) else store(name, scope)
		end,
		GetOrderedDataStore = function(_, name, scope) return store("ordered", name, scope) end,
	}
	game.GetService = function(_, name)
		return world.services[name] or error(`'{name}' is not a valid Service name`)
	end
	world.script = new("ModuleScript", new("Folder", world.ServerScriptService, { Name = "__Renium" }), { Name = "BridgePlayNames" })
	world.script.Parent.BridgeMachines = { loaded = function()
		return { watch = function(target)
			return { step = function() end, lines = function() return { if target.Name == "Barrier" then "did not move in 3 s" else `moved {target.Name}` } end }
		end }
	end }
	world.script.Parent.BridgeUnits = { loaded = function() return world.units end }
	local function run(source)
		return luau.load(source, { environment = world.environment })()
	end
	world.environment = {
		game = game,
		workspace = world.Workspace,
		script = world.script,
		task = task,
		os = { clock = function() return clock end },
		DateTime = {
			now = function() return { UnixTimestampMillis = NOW } end,
			fromUnixTimestampMillis = function(millis)
				return { ToIsoDate = function() return `{(NOW - millis) / 3600000} h ago.000Z` end }
			end,
		},
		Enum = Enum,
		Vector3 = Vector3,
		CFrame = CFrame,
		RaycastParams = { new = function() return {} end },
		OverlapParams = { new = function() return {} end },
		Instance = { new = function() return {} end },
		typeof = function(value)
			return if getmetatable(value) == Fake then "Instance" else typeof(value)
		end,
		require = load,
	}
	world.units = run(UNITS)
	world.names = run(SOURCE)
	return world
end

local function spawnCharacter(player, position)
	local model = new("Model", nil, { Name = player.Name })
	local root = part(model, "HumanoidRootPart", position or Vector3.new(0, 3, 0), Vector3.new(2, 2, 1))
	local humanoid = new("Humanoid", model, { RootPart = root, Health = 100, MaxHealth = 100, HipHeight = 2 })
	model.Parent = world.Workspace
	player.Character = model
	fire(player, "CharacterAdded", model)
	return model, humanoid, root
end
local function join(name, id)
	local player = new("Player", world.Players, { Name = name, UserId = id })
	return player, spawnCharacter(player)
end

local function get(wanted, ...)
	local given = table.pack(...)
	local values = table.pack(during(function()
		return world.names(load, wanted, table.unpack(given, 1, given.n))
	end))
	assert(values[1], values[2])
	return table.unpack(values, 2, values.n)
end
local function whyOf(unnamed, name)
	for _, entry in unnamed do
		if entry.name == name then
			return entry
		end
	end
	return error(`{name} has a value`, 2)
end
local function equal(actual, expected, what)
	if actual ~= expected then
		error(`{what}: expected {expected}, got {actual}`, 2)
	end
end
local function has(text, part, what)
	if type(text) ~= "string" or not string.find(text, part, 1, true) then
		error(`{what}: "{part}" is not in {text}`, 2)
	end
end
local function refused(callback, part, what)
	local ok, problem = during(callback)
	assert(not ok, `{what}: no error`)
	has(problem, part, what)
end

-- Players, characters and modules by their names.
studio("server")
local second = join("Player2", -2)
local first = join("Player1", -1)
local shop = { price = 5 }
new("ModuleScript", new("Folder", world.ServerScriptService, { Name = "Services" }), {
	Name = "ShopService",
	loaded = function()
		task.wait(0.1)
		return shop
	end,
})
new("ModuleScript", world.ReplicatedStorage, { Name = "Config" })
new("ModuleScript", world.ServerStorage, { Name = "Config" })
new("ModuleScript", world.StarterPlayer, { Name = "MenuController" })
local lamp = { on = true }
new("ModuleScript", new("Model", world.Workspace, { Name = "Lamp" }), { Name = "LampState", loaded = function() return lamp end })
local _, lampState = get({ "LampState" })
equal(lampState, lamp, "a module in the map")
local unnamed, me, p1, p2, found, builtin = get({ "me", "p1", "p2", "ShopService", "print" }, nil, nil, nil, nil, print)
assert(#unnamed == 0 and me == first and p1 == first and p2 == second, "players are numbered like the clients")
assert(found == shop and builtin == print, "a module comes by its name and a name the game has stays")
local notes, third, shoop, menu, lighting, gui, own = get({ "p3", "Shop", "MenuController", "Lighting", "PlayerGui", "LocalPlayer" })
assert(third == nil and shoop == nil and menu == nil and gui == nil and own == nil, "a name that nothing has is nil")
assert(lighting == world.Lighting and #notes == 5, "a service comes by its name")
equal(whyOf(notes, "p3").why, "is nil: this Play has Player1 (p1), Player2 (p2) now", "a missing player")
assert(whyOf(notes, "p3").lasting == nil and whyOf(notes, "PlayerGui").lasting, "a player may still come")
has(whyOf(notes, "PlayerGui").why, "use me.PlayerGui", "what only a client has")
assert(whyOf(notes, "Shop").why == nil and whyOf(notes, "MenuController").why == nil, "Renium looks these up in the place")
local tenth = join("Player10", -10)
second.Parent = nil
notes, me, p2, third = get({ "me", "p2", "p10", me = "Player10" })
assert(me == tenth and p2 == nil and third == tenth and #notes == 1, "a player keeps his number when another one leaves")
has(whyOf(notes, "p2").why, "Player1 (p1), Player10 (p10)", "a player who has left")
equal(select(2, get({ "char", me = "Player10" }))(), tenth.Character, "the character of the chosen me")
has(whyOf((get({ "me", me = "Player2" })), "me").why, "Player2 has left the game", "a chosen me who has left")
tenth.Parent = nil
second.Parent = world.Players
local packages = new("Folder", world.ReplicatedStorage, { Name = "Packages" })
new("ModuleScript", packages, { Name = "Signal", loaded = function() return "the linked one" end })
new("ModuleScript", new("Folder", new("Folder", packages, { Name = "_Index" }), { Name = "signal@2.0.3" }), { Name = "Signal" })
equal(select(2, get({ "Signal" })), "the linked one", "a package is one module")
refused(function() world.names(load, { "Config" }) end, "ReplicatedStorage.Config, ServerStorage.Config", "two modules of one name")

local _, char, root, hum, stand, rec, change, till, saved =
	get({ "char", "root", "hum", "stand", "rec", "change", "till", "saved" })
equal(char(), first.Character, "the character of me")
equal(root(second), second.Character:FindFirstChild("HumanoidRootPart"), "the root of a player")
equal(hum(second.Character).Health, 100, "the humanoid of a character")
refused(function() char(nil) end, "not nil", "a player who is not there")

hum(first).Health = 0
assert(hum(first).Health == 0 and char(first) == first.Character, "a chunk sees the character it killed")
local _, hum, char, root = get({ "hum", "char", "root" })
local died = clock
onFrame = function()
	if clock - died > 6 and hum and first.Character:FindFirstChildOfClass("Humanoid").Health <= 0 then
		spawnCharacter(first)
	end
end
local ok, living = during(function() return hum(first) end)
assert(ok and living.Health == 100 and clock - died < 7, `a respawn is waited for: {living}`)
onFrame = nil
living.Health = 0
_, char = get({ "char" })
refused(function() char(first) end, "Player1 is dead and did not respawn within 7 s; RespawnTime is 5", "a dead player")
living.Health = 0 / 0
died = clock
refused(function() char(first) end, "the Health of Player1 is nan", "a player whose health is no number")
assert(clock - died < 1, "a health that is no number does not change by waiting")
world.Players.CharacterAutoLoads, first.Character = false, nil
refused(function() root(first) end, "CharacterAutoLoads is off", "a player who never spawned")

-- Standing somewhere, and what the game did next.
studio("server")
local player, _, humanoid, body = join("Ann", 7)
notes, stand, rec, change, till, saved = get({ "stand", "rec", "change", "till", "saved" })
local floor = part(world.Workspace, "Baseplate", Vector3.new(0, -8, 0), Vector3.new(500, 16, 500))
local pad = part(world.Workspace, "Pad", Vector3.new(20, 1, 0), Vector3.new(4, 2, 4))
local coin = part(world.Workspace, "Coin", Vector3.new(0, 3, 40), Vector3.new(1, 1, 1), { CanCollide = false })
local function stood(where)
	body.AssemblyLinearVelocity = Vector3.new(0, -90, 0)
	local moved, report = during(function() return stand(player, where) end)
	assert(moved, report)
	return report
end
local turned = {}
player.AttributeChanged:Connect(function()
	table.insert(turned, player:GetAttribute("_ReniumFacing") or "done")
end)
local onPad = stood(pad)
equal(#notes, 0, "a character that just stands there is no news")
assert(turned[1] == Vector3.new(0, 0, 1) and turned[2] == "done", `their client is told where they face: {turned[1]}, {turned[2]}`)
assert(onPad.on == pad and onPad.at == Vector3.new(20, 5, 0), `stands on the top: {onPad.at}`)
assert(body.AssemblyLinearVelocity == Vector3.zero and onPad.touched == false, "no speed is left")
equal(stood(Vector3.new(5, 0, 5)).at, Vector3.new(5, 3, 5), "a position on the floor")
equal(stood(Vector3.new(5, 3, 5)).at, Vector3.new(5, 3, 5), "a position of the root")
-- The client of somebody who has just sat down overrules Sit, and a character that stays welded takes its seat along.
local chair = part(world.Workspace, "Chair", Vector3.new(-20, 1, 0), Vector3.new(2, 1, 2))
local weld = new("Weld", chair, { Name = "SeatWeld", Destroy = function() humanoid.SeatPart = nil end })
humanoid.SeatPart = chair
equal(stood(pad).on, pad, "out of a seat")
assert(humanoid.SeatPart == nil, "still seated")
weld.Parent, chair.Parent = nil, nil
local inAir = stood(Vector3.new(5, 80, 5))
assert(inAir.on == "nothing" and inAir.falling == nil, "a character that rests in the air does not fall")
onFrame = function()
	body.Position -= Vector3.yAxis
end
floor.CanCollide = false
has(stood(coin).falling, "Coin has CanCollide off", "a part nobody can stand on")
has(stood(Vector3.new(5, 3, 5)).falling, "no floor under this place", "a place without a floor")
floor.CanCollide, onFrame = true, nil
onFrame = function()
	if coin.Parent and (body.Position - coin.Position).Magnitude < 3 then
		fire(humanoid, "Touched", coin)
		coin.Parent = nil
	end
end
local collected = stood(coin)
assert(collected.touched and string.match(collected.gone, "^Coin was removed after 0%.?%d* s$") and collected.on == floor, `a coin is taken: {collected.gone}`)
has(whyOf(notes, "stand").why, `on Coin: {collected.gone}; it took 0.`, "a chunk that does not return the report")
equal(whyOf(notes, "stand").returned, collected.gone, "what tells that it does")
onFrame = function()
	if body.Position.X > 15 then
		player.Character:PivotTo(CFrame.new(0, 3, 0))
	end
end
local back = stood(pad)
has(back.moved, "by the game after 0.0", "a character the game moves back")
equal(back.on, floor, "where the game put it")
onFrame = nil
join("Bob", 8)
local bob = world.Players:FindFirstChild("Bob")
local beside = stood(bob)
equal(math.round((beside.at - Vector3.new(0, 3, 0)).Magnitude), 4, "beside another player")
refused(function() stand(player, world.ReplicatedStorage) end, "has no place to stand on", "a folder")
humanoid.Health = 30
new("ForceField", player.Character)
new("Script", player.Character, { Name = "Health" })
local _, dummy = get({ "dummy" })
local _, target = during(function() return dummy(pad) end)
assert(target.Name == "Dummy" and target.Parent == world.Workspace and target ~= player.Character, "a copy to hit")
assert(target:FindFirstChildOfClass("Humanoid").Health == 100 and #target:GetChildren() == 2, "whole, without shield and scripts")
equal(target:FindFirstChild("HumanoidRootPart").Position, Vector3.new(20, 5, 0), "it stands where it was asked to")
humanoid.Health = 100
local _, crowd = get({ "crowd" })
Fake.CanSetNetworkOwnership = function() return true end
Fake.SetNetworkOwner = function(root, owner) root.owner = owner end
Fake.MoveTo = function(who, place) who.walksTo = place end
local acted = {}
local ran, report = during(function()
	return crowd(3, function(index, character) table.insert(acted, `{index} {character.Name}`) end, 2)
end)
assert(ran and report.calls == "6 a second", report)
has(report.missing, "Players:GetPlayers() still gives 2", "what a crowd does not cover")
local walker = world.Workspace:FindFirstChild("Crowd2")
assert(walker:FindFirstChild("HumanoidRootPart").owner == player and walker:FindFirstChildOfClass("Humanoid").walksTo, "a client moves it, as real ones do")
walker:FindFirstChildOfClass("Humanoid").Health = 0
during(function() task.wait(4) end)
assert(world.Workspace:FindFirstChild("Crowd2") ~= walker and walker.Parent == nil, "another comes for one that died")
assert(#acted >= 23 and #acted <= 26 and acted[2] == "1 Crowd1" and acted[4] == "3 Crowd3", `{#acted} calls`)
during(function() return crowd(0) end)
local calls = #acted
during(function() task.wait(1) end)
assert(#acted == calls and world.Workspace:FindFirstChild("Crowd1") == nil, "nothing of it stays")
refused(function() crowd(400) end, "0 to 100", "too many")
refused(function() crowd(4, 5) end, "act is a function", "an act that is none")
onFrame = function()
	if humanoid.Health > 0 and body.Position.X > 15 then
		humanoid.Health = 0
	end
end
has(stood(pad).died, "after 0.0", "a pad that kills")
onFrame = nil

-- A value before and after, and the moment it rests.
studio("server")
player = join("Ann", 7)
_, stand, rec, change, till, saved = get({ "stand", "rec", "change", "till", "saved" })
local coins = new("IntValue", nil, { Name = "Coins", Value = 0 })
local function changed(what, act, seconds)
	local ran, report = during(function() return change(what, act, seconds) end)
	assert(ran, report)
	return report
end
local paid = changed(coins, function()
	task.wait(0.3)
	coins.Value = 5
	task.wait(0.1)
	coins.Value = 10
	return "paid"
end)
assert(paid.before == 0 and paid.after == 10 and paid.act == "paid", "before and after")
assert(math.abs(paid.seconds - 0.4) < 0.05 and clock < 1, `it ends once the value rests: {paid.seconds}`)
local same = changed(coins, function() error("no money") end, 2)
assert(same.before == 10 and same.after == 10 and same.note == "unchanged for 2 s", "no change is an answer")
has(same.act, "error: ", "an act that fails")
local profile = { Coins = 3, Items = { Sword = false }, Level = 1 }
local bought = changed(function() return profile end, function()
	profile.Coins, profile.Items.Sword = 1, true
end)
assert(bought.before.Coins == 3 and bought.after.Coins == 1 and bought.after.Items.Sword, "a table of the game")
assert(bought.after.Level == nil, "what stayed the same is left out")
has(changed({ level = 1, coins = coins }, function() end, 1).note, "give it as a function", "a value read once")
local early = changed(function() return profile.Stats.Wins end, function() profile.Stats = { Wins = 1 } end)
assert(string.find(early.before, "^error: ") and early.after == 1, "a value that is not there yet")
refused(function() change(world.Workspace, print) end, "what is a function that reads the value", "no value to read")
refused(function() change(profile.Coins, print) end, "not a number", "a value read too early")
refused(function() change(coins, profile.buy) end, "act is a function, not nil", "no act")
refused(function() till(profile.Coins > 3) end, "not a boolean", "a condition read too early")
local _, value, seconds = during(function()
	local from = clock
	return till(function() return clock - from > 1 and "ready" end)
end)
assert(value == "ready" and math.abs(seconds - 1) < 0.05, "till returns the value and the seconds")
local _, never, why = during(function() return till(function() return nil end, 0.5) end)
assert(never == false and why == "not within 0.5 s; it is nil", `till says what it saw: {why}`)

-- A recording goes on through respawns and puts functions back.
studio("server")
player, _, humanoid = join("Ann", 7)
_, stand, rec, change, till, saved = get({ "stand", "rec", "change", "till", "saved" })
has(rec(), "nothing is recorded yet", "no recording")
local dummy = new("Model", world.Workspace, { Name = "Dummy" })
local dummyHumanoid = new("Humanoid", dummy, { Health = 100 })
local box = new("Folder", world.Workspace, { Name = "Coins" })
local buy = new("RemoteEvent", world.ReplicatedStorage, { Name = "Buy" })
local prompt = new("ProximityPrompt", world.ReplicatedStorage, { Name = "Open" })
local stats = new("Folder", player, { Name = "leaderstats" })
coins = new("IntValue", stats, { Name = "Gold", Value = 1 })
local original = function(self, who, amount) return who.Name, amount end
local data = { Add = original, Never = function() end }
during(function()
	rec(player, dummy, box, buy, prompt)
	rec(data, "Add", "Never")
	rec(new("Model", world.Workspace, { Name = "Car" }))
	local lift = new("Folder", world.Workspace, { Name = "Lift" })
	new("Part", lift, { Name = "Platform" })
	local gates = new("Folder", world.Workspace, { Name = "Gates" })
	new("HingeConstraint", new("Model", gates, { Name = "North" }))
	new("Part", gates, { Name = "Sign" })
	local guard = new("Model", gates, { Name = "Guard" })
	new("Humanoid", guard, { Health = 100 })
	new("HingeConstraint", guard)
	local old = new("Folder", gates, { Name = "Old" })
	for _, name in { "North", "Barrier", "Barrier" } do
		new("HingeConstraint", new("Model", old, { Name = name }))
	end
	rec(lift, gates, world.Workspace)
	dummyHumanoid.PlatformStand = true
	dummyHumanoid.Health = 75
	dummyHumanoid.Health = 50
	for health = 51, 55 do
		task.wait(1)
		dummyHumanoid.Health = health
	end
	dummy.Parent = nil
	local clone = new("Model", nil, { Name = "Dummy" })
	local cloneHumanoid = new("Humanoid", clone, { Health = 100 })
	clone.Parent = world.Workspace
	cloneHumanoid.Health = 90
	humanoid.Health = 0
	fire(humanoid, "HealthChanged", 1)
	spawnCharacter(player)
	player.Character:FindFirstChildOfClass("Humanoid").Health = 80
	new("Part", box, { Name = "Coin" })
	fire(buy, "OnServerEvent", player, "Sword", { 1 }, buffer.create(12))
	fire(prompt, "Triggered", player)
	for _ = 1, 2 do
		fire(buy, "OnServerEvent", player, "Shield")
		fire(buy, "OnServerEvent", player, "Helmet")
	end
	player:SetAttribute("Level", 2)
	player:SetAttribute("_ReniumFacing", Vector3.zAxis)
	coins.Value = 4
	data:Add(player, 5)
end)
local lines = rec()
local log = table.concat(lines, "\n")
for _, line in {
	"Car: moved Car",
	"Lift: moved Lift",
	"Gates.North: moved North",
	"Gates.North[2]: moved North",
	"Workspace.North: moved North",
	"\ndid not move: Gates.Barrier, Gates.Barrier[2], Workspace.Barrier, Workspace.Barrier[2]\n",
	"Dummy: moved Dummy",
	"0 s Dummy health 100 -> 75",
	"0 s Dummy health 75 -> 50",
	"1 to 5 s Dummy health 50 -> 55 in 5 steps",
	"Dummy removed",
	"Dummy came back",
	"Dummy health 100 -> 90",
	"Ann health 100 -> 0",
	"Ann died",
	"Ann spawned",
	"Ann health 100 -> 80",
	"Coins children 0 -> 1 (+Coin)",
	'Buy (Ann, "Sword", [1], a buffer of 12 bytes)\n',
	"Open pressed\n",
	'Buy (Ann, "Shield") 2 times at once, as from a handler connected 2 times\n',
	'Buy (Ann, "Helmet") 2 times at once, as from a handler connected 2 times\n',
	"Ann@Level nil -> 2",
	"Ann Gold 1 -> 4",
	'Add (Ann, 5) -> "Ann", 5',
	"Never: 0 calls",
} do
	has(log, line, "a recorded line")
end
for _, line in { "Guard: moved", "Workspace: moved", "Ann health 0 -> 1", "_Renium" } do
	assert(not string.find(log, line, 1, true), `{line} is not the game's: {log}`)
end
equal(#rec(), #lines, "a log can be read again")
refused(function() rec(player, "Health") end, 'rec takes "Health" only after the module', "a property of a player")
refused(function() rec(box, 5) end, "its argument 2 is 5", "one bad thing among good ones")
during(function()
	rec(box)
	rec(box)
	humanoid.Health = 10
	new("Part", box, { Name = "Gem" })
	rec(player.Character:FindFirstChildOfClass("Humanoid"))
	player.Character:FindFirstChildOfClass("Humanoid").Health = 20
end)
equal(data.Add, original, "the next recording puts the functions back")
equal(table.concat(rec(), "\n"), "0 s Coins children 1 -> 2 (+Gem)\n0 s Ann health 80 -> 20", "only what the new recording names, each change once")
refused(function() rec(new("RemoteFunction", nil)) end, "nothing can listen in on the RemoteFunction", "a remote function")
refused(function() rec(nil) end, "its argument 1 is nil", "nothing to record")
refused(function() rec(table.freeze({ Add = original }), "Add") end, "its table is frozen", "a frozen module")

-- The markers of an animation come when the track gets to them, not when the
-- clip has them, and a track that is stopped early never does.
studio("server")
player, _, humanoid = join("Ann", 7)
rec = select(2, get({ "rec" }))
local function clip(marks)
	local made = new("KeyframeSequence")
	for name, at in marks do
		new("KeyframeMarker", new("Keyframe", made, { Time = at }), { Name = name })
	end
	return made
end
world.clips = { slash = clip({ Hit = 0.3, Recover = 0.6 }), walk = clip({ Step = 0.1 }) }
local animator = new("Animator", humanoid)
new("Animation", new("Script", player.Character, { Name = "Animate" }), { AnimationId = "walk" })
local function play(name, id, speed, stopsAt)
	local track = new("AnimationTrack", nil, { Name = name, Animation = { Name = name, AnimationId = id }, Speed = 1, TimePosition = 0 })
	track.GetMarkerReachedSignal = function(_, called)
		return { Connect = function(_, heard)
			assert(track[called] == nil, "one listener for each marker")
			track[called] = heard
			return { Disconnect = function() track[called] = nil end }
		end }
	end
	return track, function()
		track.TimePosition, track.Speed = 0, 1
		fire(animator, "AnimationPlayed", track)
		track.Speed = speed
		for _, marker in { { "Hit", 0.3 }, { "Recover", 0.6 } } do
			if marker[2] > stopsAt then
				break
			end
			task.wait((marker[2] - track.TimePosition) / speed)
			track.TimePosition = marker[2]
			if track[marker[1]] then
				track[marker[1]]()
			end
		end
		fire(track, "Stopped")
	end
end
local slash, swing = play("Slash", "slash", 2, 0.6)
local _, cut = play("Cut", "slash", 1, 0.4)
local _, walk = play("Walk", "walk", 1, 0)
local _, unloaded = play("Animation", "gone", 1, 0)
during(function()
	rec(player)
	swing()
	task.wait(1)
	swing()
	cut()
	walk()
	unloaded()
end)
log = table.concat(rec(), "\n")
for _, line in {
	"0 s Ann plays Slash at speed 2\n",
	'0.15 s Ann Slash marker "Hit" 0.15 s after it began, 0.3 s into the clip\n',
	'0.3 s Ann Slash marker "Recover" 0.3 s after it began, 0.6 s into the clip\n',
	'1.45 s Ann Slash marker "Hit" 0.15 s after it began, 0.3 s into the clip\n',
	"Ann plays Cut\n",
	'Ann Cut stopped before its marker "Recover" at 0.6 s of the clip\n',
	"Ann plays gone",
} do
	has(log, line, "what an animation does")
end
assert(not string.find(log, "Walk", 1, true) and slash.Hit, log)

-- Units are told by how they moved, and values of a function by their changes.
studio("server")
player, _, humanoid = join("Ann", 7)
rec = select(2, get({ "rec" }))
part(world.Workspace, "Ground", Vector3.new(0, -5, 0), Vector3.new(400, 10, 400))
part(world.Workspace, "Tower", Vector3.new(60, 10, 0), Vector3.new(24, 20, 10))
local raiders = new("Folder", world.Workspace, { Name = "Raiders" })
local function raider(at, name)
	local model = new("Model", nil, { Name = name or "Raider" })
	local root = part(model, "HumanoidRootPart", at, Vector3.new(2, 2, 1))
	local walks = new("Humanoid", model, { RootPart = root, Health = 80, HipHeight = 2, WalkSpeed = 16, WalkToPoint = Vector3.new(900, 0, 0) })
	model.Parent = raiders
	return root, walks
end
local state, gap = "Patrol", 0
during(function()
	rec(raiders, "squad", function() return { state = state, size = 5 } end, "gap", function() return gap end)
	local walker = raider(Vector3.new(0, 3, 0))
	raider(Vector3.new(0, 3, 40))
	raider(Vector3.new(0.5, 3, 40))
	local jerks = raider(Vector3.new(-90, 3, 90))
	raider(Vector3.new(150, 9, 90))
	local falls = raider(Vector3.new(250, 3, 60))
	local pooled, dies = raider(Vector3.new(-50, 3, 0), "Leader")
	select(2, raider(Vector3.new(0, 3, -40))).Health = 0
	onFrame = function()
		walker.Position += Vector3.new(16 * FRAME, 0, 0)
		if clock % 0.6 < 0.35 then
			jerks.Position += Vector3.new(16 * FRAME, 0, 0)
		end
		if clock > 2 then
			falls.Position += Vector3.new(16, -196 * (clock - 2), 0) * FRAME
		end
		gap = 10 + math.sin(clock * 9)
	end
	task.wait(1)
	dies.Health = 0
	state = "Chase"
	task.wait(1)
	pooled.Parent.Parent = world.ServerStorage
	task.wait(1)
	dies.Health, pooled.Position, dies.WalkToPoint = 80, Vector3.new(-90, 3, 0), Vector3.zero
	pooled.Parent.Parent = raiders
	task.wait(3)
	onFrame = nil
end)
log = table.concat(rec(), "\n")
for _, line in {
	"Raiders: 8 units in 6 s, 7 at once at 0.1 s, 7 now; each walked ",
	" studs, at 1", " studs/s while moving, 8 spawns, 1 died, 1 dead from the start",
	"Raiders: 1 of 8 fell, Raider #6 1534.4 studs at 5.9 s; at 251.6,1.9,60",
	"Raiders: 3 of 8 walked on the spot for 3 s or more, most Raider #",
	"x2",
	"Raiders: 1 of 8 stood inside something solid, Raider #1; at ",
	"(Workspace.Tower)",
	"Raiders: 1 of 8 stopped for a moment again and again on the way, Raider #4; at ",
	"Raiders: 1 of 8 floated above the floor, Raider #5 by 6 studs; at 150,9,90 (Workspace.Ground)",
	"stood within 1 stud of another on average, 2 of ",
	"unchanged: squad size 5",
	's squad state "Patrol" -> "Chase"',
	"gap 10.15 -> 9.44, lowest 9 at ", "highest 11 at ",
} do
	has(log, line, "how the units moved")
end
has(string.match(log, "again and again on the way[^\n]*"), "(Workspace.Ground)", "what the units stood on")
for _, part in { "children", "changed place" } do
	assert(not string.find(log, part, 1, true), `a unit that comes back from a pool or falls did not jump: {log}`)
end
-- The places a function gives are units too.
local shots = { Bolt = Vector3.new(0, 3, 0) }
during(function()
	rec("shots", function() return shots end)
	onFrame = function()
		for name, at in shots do
			shots[name] = at + Vector3.new(16 * FRAME, 0, 0)
		end
	end
	task.wait(1)
	shots.Stone = Vector3.new(0, 3, 50)
	task.wait(1)
	onFrame = nil
end)
has(table.concat(rec(), "\n"), "shots: 2 units in 2 s", "the places a function gives")
raiders = new("Folder", world.Workspace, { Name = "Shakers" })
during(function()
	rec(raiders)
	local shakes = raider(Vector3.new(0, 3, 40))
	onFrame = function()
		shakes.Position += Vector3.new(if clock % 0.2 < 0.1 then 16 * FRAME else -16 * FRAME, 0, 0)
	end
	task.wait(4)
	onFrame = nil
end)
has(table.concat(rec(), "\n"), "Shakers: turned back and forth; at 0.5,3,40 (Workspace.Ground)", "a unit that shakes")
studio("client")
player = join("Ann", 7)
world.Players.LocalPlayer = player
rec = select(2, get({ "rec" }))
raiders = new("Folder", world.Workspace, { Name = "Raiders" })
during(function()
	local roots = {}
	for row = 1, 3 do
		local root = raider(Vector3.new(0, 3, 40 * row))
		table.insert(roots, root)
		new("Animator", root.Parent, { GetPlayingAnimationTracks = function() return if row == 1 then { "Walk" } else {} end })
	end
	local falls = raider(Vector3.new(250, 900, 60))
	table.insert(roots, player.Character:FindFirstChild("HumanoidRootPart"))
	rec(raiders, player)
	onFrame = function()
		for _, root in roots do
			root.Position += Vector3.new(16 * FRAME, 0, 0)
		end
		falls.Position -= Vector3.new(0, if clock * 5 % 1 < 0.5 then 500 else 100, 0) * FRAME
	end
	task.wait(0.8)
	onFrame = nil
	task.wait(2)
end)
log = table.concat(rec(), "\n")
has(log, "Raiders: 2 of 4 walked with no animation playing, Raider #", "a short walk counts")
has(log, "Ann: walked 10.9 studs in 2.8 s, at 15.6 studs/s while moving", "how far a player walked")
assert(not string.find(log, "changed place", 1, true), `an uneven fall is no jump: {log}`)

-- What the stores hold for a player.
studio("server")
player = join("Ann", 7)
_, saved = get({ "saved" })
local function held(who)
	local ran, report = during(function() return saved(who) end)
	assert(ran, report)
	return report
end
has(held(player), "--saves copy", "a Play with real saves")
world.script:SetAttribute("Stores", serde.encode("json", {
	{ "Players", "global", "Player_7", false },
	{ "Top", "global", "7", true },
	{ "Players", "global", "Player_77", false },
	{ "Settings", "global", "all", false },
}))
has(held(player), "nothing is saved for Ann yet; the game read", "nothing saved")
world.stored["Players/global/Player_7"] = { Coins = 3 }
world.stored["ordered/Top/global/7"] = 12
world.stored["Players/global/Player_77"] = { Coins = 9 }
local report = held(player)
assert(report["Players/Player_7"].Coins == 3 and report["Top/7"] == 12, "each key of the player")
assert(report["Players/Player_77"] == nil and report["Settings/all"] == nil, "no key of anybody else")
has(held((join("Bob", -1))), "no key with Bob or -1 in it; its keys: ", "a player without a key")
has(held("Player2"), "no key with Player2 or -2 in it", "a player who has left the test")
has(whyOf((get({ "p2" })), "p2").why, 'saved("Player2") has the saves', "what tells of a player who left")

studio("client")
player = join("Ann", 7)
join("Aaron", 8)
world.Players.LocalPlayer = player
_, me, p1, saved = get({ "me", "p1", "saved" })
assert(me == player and p1.Name == "Aaron", "me is the player of this client")
has(saved(player), "rbx l --server", "saves on a client")

-- Whom the camera follows, also when that one goes.
local mate = new("Model", world.Workspace, { Name = "Aaron" })
local watched = new("Humanoid", mate, { Health = 100, RootPart = { AssemblyLinearVelocity = Vector3.new(0, -120, 0) } })
local camera = new("Camera", world.Workspace, { CameraType = Enum.CameraType.Custom, CameraSubject = player.Character:FindFirstChildOfClass("Humanoid") })
world.Workspace.CurrentCamera = camera
rec = select(2, get({ "rec" }))
during(function()
	rec(player, camera)
	task.wait(0.1)
	for _, step in {
		function() camera.CameraSubject = watched end,
		function() watched.RootPart = nil end,
		function() watched.Health = 0 end,
		function() mate.Parent = nil end,
		function() camera.CameraSubject = nil end,
	} do
		step()
		task.wait(0.1)
	end
end)
local seen = {}
for _, line in rec() do
	table.insert(seen, string.match(line, "s the camera follows .+ %-> (.+)"))
end
equal(table.concat(seen, " "), '"Aaron (falling)" "Aaron" "Aaron (dead)" "Aaron (removed)" "nothing"', "whom the camera follows")

-- Away and back, so that a thing streams out and in.
local restream = select(2, get({ "restream" }))
local chest = new("Model", world.Workspace, { Name = "Chest", ModelStreamingMode = { Name = "Default" } })
refused(function() restream(chest) end, "Workspace.StreamingEnabled is off", "a place without streaming")
world.Workspace.StreamingEnabled = true
refused(function() restream(chest) end, "Chest has no part", "a model without a part")
local lid = part(chest, "Lid", Vector3.zero, Vector3.one)
local walker, streams = player.Character:FindFirstChild("HumanoidRootPart"), true
onFrame = function()
	local isFar = walker.CFrame.Position.Magnitude > 9000
	if streams and isFar ~= (lid.Parent == nil) then
		lid.Parent = if isFar then nil else chest
	end
end
local home = walker.CFrame
local ran, tour = during(function() return restream(chest) end)
assert(ran and string.find(tour.gone, "^after 0.%d+ s$") and string.find(tour.back, "^after 0.%d+ s$"), tour)
assert(walker.CFrame == home and lid.Parent == chest, "back where it was")
streams = false
refused(function() restream(chest) end, "StreamOutBehavior is Opportunistic", "a place that keeps what is far away")
chest.ModelStreamingMode = { Name = "Persistent" }
refused(function() restream(lid) end, "Chest never leaves a client: its ModelStreamingMode is Persistent", "a persistent model")
onFrame = nil
assert(select(2, get({ "PlayerGui" })) == nil and select(2, get({ "LocalPlayer" })) == player, "names only a client has")
player.GetNetworkPing = function() return 0.1 end
local fuzz = select(2, get({ "fuzz" }))
local got = {}
local answers = new("RemoteFunction", world.ReplicatedStorage, { Name = "Buy" })
answers.InvokeServer = function(_, item, amount)
	table.insert(got, { item, amount })
	task.wait(0.1)
	return item == "Sword" and amount == 2
end
local ran, tried = during(function() return fuzz(answers, "Sword", 2) end)
assert(ran, tried)
assert(tried.sent == #got and tried.answers["true"] == tried.flood and tried.answers["false"] == #got - tried.flood, "each call is sent and its answer told")
local odd = {}
for _, call in got do
	odd[`{call[1]} {call[2]}`] = true
end
assert(odd["nil nil"] and odd["Sword nan"] and odd["Sword -2"] and odd["nil 2"] and odd["sword 2"] == nil and odd["SWORD 2"], "one argument at a time is wrong")
refused(function() fuzz(player) end, "remote is a RemoteEvent or RemoteFunction", "not a remote")
has(whyOf((get({ "server" })), "server").why, "only the Edit window can", "servers beside a running one")

studio("edit")
new("ModuleScript", world.StarterPlayer, { Name = "MenuController", loaded = function() return "menu" end })
notes, me, menu, till, stand, lighting = get({ "me", "MenuController", "till", "stand", "Lighting" })
assert(me == nil and stand == nil and menu == "menu" and till and lighting == world.Lighting, "Edit has the names that need no Play")
has(whyOf(notes, "me").why, "works only in Play", "a player in Edit")
assert(whyOf(notes, "stand").lasting and #notes == 2, "which does not change")
-- A server beside the one that runs loads the modules with a `require` of its own.
world.script.Parent.BridgeServers = { loaded = function()
	return function(own) return function(name) return own.module(name, own.load) end, "on" end
end }
local _, server, skip = get({ "server", "skip", apart = function(module) return `{module.Name} apart` end })
equal(`{server("MenuController")} {skip}`, "MenuController apart on", "what such a server loads")
refused(function() server("Nobody") end, "no ModuleScript is called Nobody", "a module the game does not have")

-- The live saves of a player, from the Edit window.
_, saved = get({ "saved" })
local HOUR = 3600000
local function v(id, hours, value)
	return { id = id, at = NOW - hours * HOUR, value = value }
end
world.game.GameId = 0
refused(function() saved("Ann") end, "this place is not published", "an unpublished place")
world.game.GameId = 5
world.Players.GetUserIdFromNameAsync = function(_, name) return if name == "Ann" then 7 else error("no") end
world.Players.GetNameFromUserIdAsync = function() return "Ann" end
refused(function() saved("Nobody") end, "Roblox has no user called Nobody", "a player who does not exist")
world.live = {
	Main_v2 = {
		["global/player_7"] = { v("v1", 800, { coins = 1 }), v("v2", 30, { coins = 5200, hat = "Party" }), v("v3", 0.5, { coins = 140, hat = "Party" }) },
		["global/Player7"] = { v("v1", 900, { coins = 5200 }) },
		["global/Player7123456"] = { v("v1", 1, { coins = 2 }) },
	},
	Old = { ["global/Player7"] = { v("v1", 1, 3) } },
}
new("ModuleScript", world.ServerScriptService, {
	Name = "Data",
	Source = 'local store = DataStoreService:GetDataStore(Config.Name) local Config = { Name = "Main_v2" } DataStoreService:GetDataStore("Codes") local key = "player_" .. player.UserId',
})
local found = held("Ann")
local now = found["Main_v2/player_7"]
assert(now.now.coins == 140 and now.savedAt == "0.5 h agoZ, 30 min ago", now.savedAt)
local was = now.was["30 h agoZ"]
assert(was.coins == 5200 and was.hat == nil, "an earlier value has only what differs")
assert(now.was["800 h agoZ"].coins == 1, "the value of last week is asked for by its time")
assert(found["Main_v2/Player7"].now.coins == 5200 and found["Main_v2/Player7"].was == nil, "a spelling only other keys have")
assert(found["Old/Player7"] == nil and found.Codes == nil and found["Main_v2/Player7123456"] == nil, "only the stores the scripts name")
has(held(12345), "no key with Ann or 12345 in ", "a player without a save")

local function give(saves)
	saves["Main_v2/player_7"].coins += saves["Main_v2/Player7"].coins
end
local ran, report = during(function() return saved("7", give) end)
assert(ran and report["Main_v2/player_7"].before.coins == 140 and report["Main_v2/player_7"].after.coins == 5340, report)
assert(report["Main_v2/player_7"].note == nil, "half an hour without a save")
ran, report = during(function() return saved("Ann", give) end)
has(report["Main_v2/player_7"].note, "0 min ago: if the player is in the game, that server overwrites this", "a save of right now")
assert(held("Ann")["Main_v2/player_7"].now.coins == 10540 and report["Main_v2/Player7"] == nil, "only what changed is written")
world.meanwhile = function()
	table.insert(world.live.Main_v2["global/player_7"], v("v9", 0, { coins = 1 }))
end
ran, report = during(function() return saved("Ann", give) end)
has(report["Main_v2/player_7"], "not written: the game saved it in between", "a save that changed")
world.meanwhile = nil
refused(function() saved("Ann", function(saves) saves["Main_v2/player_7"] = nil end) end, "is nil after the change", "a key without a value")
refused(function() saved("Ann", function(saves) saves.coins = 5 end) end, "This player has no key coins, so nothing was written; there are Main_v2/", "a key he does not have")
print("Play chunks find players, modules and what happened by name")
