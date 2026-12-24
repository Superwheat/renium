local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")
local serde = require("@lune/serde")

local Vector3, CFrame, Enum = roblox.Vector3, roblox.CFrame, roblox.Enum
local SOURCE = fs.readFile("tools/plugin_ws_bridge/BridgePlayNames.module.luau")
local FRAME = 1 / 60
local SUPER = {
	Part = "BasePart",
	SpawnLocation = "BasePart",
	BasePart = "PVInstance",
	Model = "PVInstance",
	Workspace = "Model",
	IntValue = "ValueBase",
	Script = "LuaSourceContainer",
}
local EVENTS = {
	"ChildAdded", "ChildRemoved", "AttributeChanged", "HealthChanged", "Died", "Touched", "Changed", "CharacterAdded",
	"OnServerEvent",
}

local clock, waiting, onFrame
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
	local fields = { ClassName = class, Name = class }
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
		end
		if value then
			table.insert(rawget(value, "children"), instance)
			fire(value, "ChildAdded", instance)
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
	return self:FindFirstChild("HumanoidRootPart").CFrame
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
	clock, waiting, onFrame = 0, {}, nil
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
		Heartbeat = { Wait = function() return task.wait() end },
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
	world.services.DataStoreService = {
		GetDataStore = function(_, name, scope) return store(name, scope) end,
		GetOrderedDataStore = function(_, name, scope) return store("ordered", name, scope) end,
	}
	game.GetService = function(_, name)
		return world.services[name] or error(`'{name}' is not a valid Service name`)
	end
	world.script = new("ModuleScript", new("Folder", world.ServerScriptService, { Name = "__Renium" }), { Name = "BridgePlayNames" })
	world.names = luau.load(SOURCE, {
		environment = {
			game = game,
			workspace = world.Workspace,
			script = world.script,
			task = task,
			os = { clock = function() return clock end },
			Enum = Enum,
			Vector3 = Vector3,
			CFrame = CFrame,
			RaycastParams = { new = function() return {} end },
			Instance = { new = function() return {} end },
			typeof = function(value)
				return if getmetatable(value) == Fake then "Instance" else typeof(value)
			end,
			require = load,
		},
	})()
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
world.Players.CharacterAutoLoads, first.Character = false, nil
refused(function() root(first) end, "CharacterAutoLoads is off", "a player who never spawned")

-- Standing somewhere, and what the game did next.
studio("server")
local player, _, humanoid, body = join("Ann", 7)
_, stand, rec, change, till, saved = get({ "stand", "rec", "change", "till", "saved" })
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
assert(turned[1] == Vector3.new(0, 0, 1) and turned[2] == "done", `his client is told where he faces: {turned[1]}, {turned[2]}`)
assert(onPad.on == pad and onPad.at == Vector3.new(20, 5, 0), `stands on the top: {onPad.at}`)
assert(body.AssemblyLinearVelocity == Vector3.zero and onPad.touched == false, "no speed is left")
equal(stood(Vector3.new(5, 0, 5)).at, Vector3.new(5, 3, 5), "a position on the floor")
equal(stood(Vector3.new(5, 3, 5)).at, Vector3.new(5, 3, 5), "a position of the root")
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
assert(collected.touched and collected.gone == "Coin was removed" and collected.on == floor, "a coin is taken")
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
local stats = new("Folder", player, { Name = "leaderstats" })
coins = new("IntValue", stats, { Name = "Gold", Value = 1 })
local original = function(self, who, amount) return who.Name, amount end
local data = { Add = original, Never = function() end }
during(function()
	rec(player, dummy, box, buy)
	rec(data, "Add", "Never")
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
	spawnCharacter(player)
	player.Character:FindFirstChildOfClass("Humanoid").Health = 80
	new("Part", box, { Name = "Coin" })
	fire(buy, "OnServerEvent", player, "Sword", { 1 })
	player:SetAttribute("Level", 2)
	coins.Value = 4
	data:Add(player, 5)
end)
local lines = rec()
local log = table.concat(lines, "\n")
for _, line in {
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
	'Buy (Ann, "Sword", [1])',
	"Ann@Level nil -> 2",
	"Ann Gold 1 -> 4",
	'Add (Ann, 5) -> "Ann", 5',
	"Never: 0 calls",
} do
	has(log, line, "a recorded line")
end
equal(#rec(), #lines, "a log can be read again")
refused(function() rec(player, "Health") end, 'rec takes "Health" only after the module', "a property of a player")
refused(function() rec(box, 5) end, "its argument 2 is 5", "one bad thing among good ones")
during(function()
	rec(box)
	rec(box)
	humanoid.Health = 10
	new("Part", box, { Name = "Gem" })
end)
equal(data.Add, original, "the next recording puts the functions back")
equal(table.concat(rec(), "\n"), "0 s Coins children 1 -> 2 (+Gem)", "only what the new recording names, each change once")
refused(function() rec(new("RemoteFunction", nil)) end, "nothing can listen in on the RemoteFunction", "a remote function")
refused(function() rec(nil) end, "its argument 1 is nil", "nothing to record")
refused(function() rec(table.freeze({ Add = original }), "Add") end, "its table is frozen", "a frozen module")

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

studio("client")
player = join("Ann", 7)
join("Aaron", 8)
world.Players.LocalPlayer = player
_, me, p1, saved = get({ "me", "p1", "saved" })
assert(me == player and p1.Name == "Aaron", "me is the player of this client")
has(saved(player), "rbx l --server", "saves on a client")
assert(select(2, get({ "PlayerGui" })) == nil and select(2, get({ "LocalPlayer" })) == player, "names only a client has")

studio("edit")
new("ModuleScript", world.StarterPlayer, { Name = "MenuController", loaded = function() return "menu" end })
notes, me, menu, till, stand, lighting = get({ "me", "MenuController", "till", "stand", "Lighting" })
assert(me == nil and stand == nil and menu == "menu" and till and lighting == world.Lighting, "Edit has the names that need no Play")
has(whyOf(notes, "me").why, "works only in Play", "a player in Edit")
assert(whyOf(notes, "stand").lasting and #notes == 2, "which does not change")
print("Play chunks find players, modules and what happened by name")
