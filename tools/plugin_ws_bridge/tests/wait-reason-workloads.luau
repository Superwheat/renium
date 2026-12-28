local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")

local Vector3 = roblox.Vector3
local signal = { Connect = function() return { Disconnect = function() end } end }
local SUPERCLASS = {
	Workspace = "Model",
	Model = "PVInstance",
	Part = "BasePart",
	BasePart = "PVInstance",
	Script = "LuaSourceContainer",
	ModuleScript = "LuaSourceContainer",
}
local PROPERTIES = {
	Frame = { Visible = true },
	StringValue = { Value = "" },
	Script = { Source = "" },
	ModuleScript = { Source = "" },
	Model = { ModelStreamingMode = { Name = "Default" } },
	Workspace = { StreamingEnabled = true, StreamingTargetRadius = 256 },
	Players = { PlayerRemoving = { Connect = function() end } },
}

local Fake = {}
Fake.__index = function(instance, key)
	local value = rawget(instance, "props")[key]
	if value == nil then
		value = Fake[key]
	end
	if value == nil and key ~= "Parent" then
		error(`{key} is not a valid member of {instance.ClassName} "{instance:GetFullName()}"`)
	end
	return value
end
Fake.__newindex = function(instance, key, value)
	local props = rawget(instance, "props")
	if key == "Parent" then
		if props.Parent then
			local siblings = rawget(props.Parent, "children")
			table.remove(siblings, table.find(siblings, instance))
		end
		table.insert(rawget(value, "children"), instance)
	end
	props[key] = value
end
function Fake:IsA(className)
	local current = self.ClassName
	while current and current ~= className do
		current = SUPERCLASS[current]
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
		table.move(child:GetDescendants(), 1, 1e5, #found + 1, found)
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
local function ancestor(instance, accepts)
	local current = instance.Parent
	while current and not accepts(current) do
		current = current.Parent
	end
	return current
end
function Fake:FindFirstAncestor(name)
	return ancestor(self, function(current) return current.Name == name end)
end
function Fake:FindFirstAncestorWhichIsA(className)
	return ancestor(self, function(current) return current:IsA(className) end)
end
function Fake:IsDescendantOf(other)
	return ancestor(self, function(current) return current == other end) ~= nil
end
function Fake:GetFullName()
	return if self.Parent and self.Parent.ClassName ~= "DataModel"
		then `{self.Parent:GetFullName()}.{self.Name}`
		else self.Name
end
function Fake:GetAttributes()
	return self.Attributes
end
function Fake:GetBoundingBox()
	return { Position = self.At }, Vector3.new(40, 0, 0)
end

local function new(className, parent, name, props)
	local instance = setmetatable({
		props = { ClassName = className, Name = name or className, Attributes = {} },
		children = {},
	}, Fake)
	for _, set in { PROPERTIES[className] or {}, props or {} } do
		for key, value in set do
			rawget(instance, "props")[key] = value
		end
	end
	if parent then
		instance.Parent = parent
	end
	return instance
end

local place = new("DataModel", nil, "Place")
local plugged = {
	HttpService = { GenerateGUID = function() return "reasons" end },
	LogService = { MessageOut = signal, GetLogHistory = function() return {} end },
	RunService = { IsServer = function() return true end },
	StudioTestService = {},
	UserInputService = {},
}
rawget(place, "props").BindToClose = function() end
rawget(place, "props").GetService = function(_, name)
	return plugged[name] or place:FindFirstChild(name)
end
local services = {}
for _, name in { "Workspace", "Players", "ServerStorage", "ServerScriptService", "StarterGui", "StarterPlayer", "CoreGui" } do
	services[name] = new(name, place)
end
local root = new("Part", nil, "HumanoidRootPart", {
	Position = Vector3.new(0, 0, 0),
	AssemblyLinearVelocity = Vector3.new(0, 0, 0),
})
local character = new("Model", services.Workspace, "Ann", { PrimaryPart = root })
root.Parent = character
local ann = new("Player", services.Players, "Ann", { Character = character, ReplicationFocus = false })
new("PlayerGui", ann, "PlayerGui")
rawget(services.Players, "props").GetPlayers = function() return { ann } end

local codec = {}
local RuntimeApi = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeRuntimeApi.module.luau"), {
	environment = {
		game = place,
		task = { delay = function() end },
		script = { Parent = { BridgeValueCodec = codec, BridgeNews = require("./bridge-news")(), BridgeRun = require("./bridge-run")(codec, { game = place }) } },
		require = function(module) return module end,
	},
})()
local api = RuntimeApi.create({}, { runtimeId = "reasons", bridgeRole = "play-server" })

local function explain(name, parent, client, seconds, awaited)
	return api.explainMissing({
		awaited = awaited,
		asked = { { parent or "Workspace.Lobby", name } },
		client = client,
		seconds = seconds or 5,
	}).answers[1]
end
local function says(answer, text, lasting)
	assert(string.find(answer.reason, text, 1, true), answer.reason)
	assert(answer.lasting == lasting, `{answer.reason}: {answer.lasting}`)
end

local lobby = new("Folder", services.Workspace, "Lobby")
local far = new("Model", lobby, "Tower", { At = Vector3.new(900, 0, 0) })
new("Folder", services.ServerStorage, "Vault")
new("Frame", services.StarterGui, "Shop")
new("CoreScript", services.CoreGui, "Topbar")
local rounds = new("ModuleScript", services.ServerScriptService, "Rounds", {
	Source = [[map.Name = theme .. "Map" part.Name = "Slot" .. index frame.Visible = true
	frame:GetPropertyChangedSignal("Visible"):Connect(update)]],
})
new("StringValue", services.ServerStorage, "Theme", { Value = "Desert" })
new("ModuleScript", new("ModuleScript", services.StarterPlayer, "PlayerModule", { Source = "return {}" }), "Click", {
	Source = "humanoid:MoveTo(point)",
})

says(explain("Tower", nil, true), "Workspace.Lobby.Tower exists on the server but is not streamed in", true)
says(explain("Tower", nil, true), "--pos 900,0,0", true)
assert(explain("Tower").reason == nil and explain("Tower").lasting == nil, "it is there by now")
root.AssemblyLinearVelocity = Vector3.new(0, 0, 16)
says(explain("Tower", nil, true), "not streamed in", false)
root.AssemblyLinearVelocity = Vector3.new(0, 0, 0)
rounds.Source ..= " character:PivotTo(spawn)"
says(explain("Tower", nil, true), "not streamed in", false)
rounds.Source = string.gsub(rounds.Source, " character:PivotTo%(spawn%)", "")
far.At = Vector3.new(270, 0, 0)
says(explain("Tower", nil, true), "not streamed in", false)
far.At = Vector3.new(900, 0, 0)
far.ModelStreamingMode = { Name = "Persistent" }
says(explain("Tower", nil, true), "exists on the server but not on this client", false)
says(explain("Vault", "ServerStorage", true), "only the server has ServerStorage.Vault", true)
says(explain("PlayerGui", "Players.Ann", true), "wait with -p Ann", true)

says(explain("Towr"), "Workspace.Lobby has Tower, no Towr", true)
says(explain("Visible"), "no Visible", true)
local parked = explain("Vault")
says(parked, "no Vault", false)
assert(parked.elsewhere == "ServerStorage.Vault")
for _, name in { "DesertMap", "Slot12", "Slots", "12", "SeatWeld" } do
	says(explain(name), `no {name}`, false)
end
says(explain("Hat", "Workspace.Ann"), "Workspace.Ann has HumanoidRootPart, no Hat", false)
says(explain("Bob", "Players"), "Players has Ann, no Bob", false)
assert(explain("Towr", "Workspace.Gone").reason == nil and explain("Towr", "Workspace.Gone").lasting)

local both = api.explainMissing({ asked = { { "Workspace.Lobby", "Towr" }, { "ServerStorage", "Vault" }, { "Players", "Bob" } }, seconds = 5 }).answers
says(both[1], "no Towr", true)
assert(#both == 3 and next(both[2]) == nil, "one that is there has no reason")
says(both[3], "no Bob", false)

local source = rounds.Source
rounds.Source = source .. [[ value.Name = "Visible"]]
says(explain("Visible"), "no Visible", false)
rounds.Source = source .. " store:GetAsync(key)"
says(explain("Towr"), "no Towr", false)
says(explain("Towr", nil, false, 20), "no Towr", true)
rounds.Source = source .. " InsertService:LoadAsset(id)"
says(explain("Towr", nil, false, 20), "no Towr", false)
rounds.Source = source .. [[ workspace.Lobby:WaitForChild("Towr")]]
says(explain("Towr"), "no Towr", false)
says(explain("Towr", nil, false, 5, true), "no Towr", true)
local run = new("Folder", services.ServerScriptService, "__Renium")
new("ModuleScript", run, "BridgePlayNames", { Source = "store:GetAsync(key)" })
new("Script", services.ServerScriptService, "__ReniumServerRunner_1", { Source = "return JSONDecode" })
says(explain("Towr", nil, false, 5, true), "no Towr", true)
rounds.Source = ""
says(explain("Towr"), "no Towr", false)
rounds.Source = source
rawget(ann, "props").Character = nil
rawget(services.Players, "props").GetPlayers = function() return {} end
says(explain("Towr"), "no Towr", false)

print("Wait reasons: streamed out, misspelled and still possible children passed")
