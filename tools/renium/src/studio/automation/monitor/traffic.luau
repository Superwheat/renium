-- Which remotes and which changes replicate, counted on the side that receives
-- a remote and on the server for changes. Sizes are what the values take when
-- written plainly; `engine` is what really went over the connection.
local RunService, Stats, Reflection = game:GetService("RunService"), game:GetService("Stats"), game:GetService("ReflectionService")
local SERVER = RunService:IsServer()
local PLACES = { "Workspace", "ReplicatedStorage", "ReplicatedFirst", "Players", "Teams", "Lighting", "SoundService", "StarterGui", "StarterPack", "StarterPlayer", "TextChatService", "MaterialService" }
local connections, remotes, changes = {}, {}, {}

local SIZES = { ["nil"] = 1, boolean = 1, number = 9, Vector3 = 13, CFrame = 20, Vector2 = 9, Color3 = 13, UDim2 = 17, UDim = 9,
	BrickColor = 3, EnumItem = 3, Instance = 5 }
-- What Studio reports beside the property that is really sent.
local DERIVED = { BrickColor = true, Position = true, Orientation = true, Rotation = true, WorldCFrame = true, WorldPosition = true,
	WorldOrientation = true, WorldAxis = true, WorldSecondaryAxis = true, LocalTransparencyModifier = true }
local classes = {}
local function isSent(class, property)
	local known = classes[class]
	if not known then
		known = {}
		for _, member in Reflection:GetPropertiesOfClass(class) do
			known[member.Name] = member.Permits.Write ~= nil and not DERIVED[member.Name]
		end
		classes[class] = known
	end
	return known[property]
end
local function size(value, depth)
	local kind = typeof(value)
	if kind == "string" then
		return #value + 2
	elseif kind == "buffer" then
		return buffer.len(value) + 2
	elseif kind == "table" and depth < 8 then
		local sum = 2
		for key, item in value do
			sum += size(item, depth + 1) + if type(key) == "number" then 0 else size(key, depth + 1)
		end
		return sum
	end
	return SIZES[kind] or 9
end

local function count(list, name, bytes)
	local entry = list[name]
	if not entry then
		entry = { name = name, times = 0, bytes = 0 }
		list[name] = entry
		list[#list + 1] = entry
	end
	entry.times += 1
	entry.bytes += bytes
end

local function path(instance)
	return instance:GetFullName()
end

local function listen(instance)
	if instance:IsA("RemoteEvent") or instance:IsA("UnreliableRemoteEvent") then
		local signal = if SERVER then instance.OnServerEvent else instance.OnClientEvent
		connections[#connections + 1] = signal:Connect(function(...)
			local bytes = 2
			for index = if SERVER then 2 else 1, select("#", ...) do
				bytes += size((select(index, ...)), 0)
			end
			count(remotes, path(instance), bytes)
		end)
	end
end

local roots = {}
for _, name in PLACES do
	roots[#roots + 1] = game:GetService(name)
end
for _, root in roots do
	for _, remote in root:QueryDescendants("RemoteEvent, UnreliableRemoteEvent") do
		listen(remote)
	end
end
if SERVER then
	local function replicates(instance)
		for _, root in roots do
			if instance:IsDescendantOf(root) then
				return true
			end
		end
		return false
	end
	local function attributes(instance)
		if next(instance:GetAttributes()) ~= nil then
			connections[#connections + 1] = instance.AttributeChanged:Connect(function(name)
				count(changes, `{path(instance)} attribute {name}`, size(instance:GetAttribute(name), 0) + #name + 6)
			end)
		end
	end
	for _, root in roots do
		for _, instance in root:QueryDescendants("Instance") do
			attributes(instance)
		end
	end
	local added = {}
	connections[#connections + 1] = game.ItemChanged:Connect(function(instance, property)
		if property == "Parent" and added[instance] then
			added[instance] = nil
		elseif typeof(instance) == "Instance" and isSent(instance.ClassName, property) and replicates(instance) then
			local ok, value = pcall(function()
				return instance[property]
			end)
			if ok then
				count(changes, `{path(instance)}.{property}`, size(value, 0) + 4)
			end
		end
	end)
	connections[#connections + 1] = game.DescendantAdded:Connect(function(instance)
		listen(instance)
		if replicates(instance) then
			added[instance] = true
			attributes(instance)
			count(changes, `new {instance.ClassName} in {path(instance.Parent)}`, 40)
		end
	end)
end
local RATES = { receivedKbPerSecond = "DataReceiveKbps", sentKbPerSecond = "DataSendKbps", physicsReceivedKbPerSecond = "PhysicsReceiveKbps",
	physicsSentKbPerSecond = "PhysicsSendKbps" }
local engine, beats, started = {}, 0, os.clock()
connections[#connections + 1] = RunService.Heartbeat:Connect(function()
	beats += 1
	for name, member in RATES do
		engine[name] = (engine[name] or 0) + Stats[member]
	end
end)
task.wait(SECONDS)
for _, connection in connections do
	connection:Disconnect()
end
local seconds = os.clock() - started
local function listed(list)
	table.sort(list, function(a, b)
		return a.bytes > b.bytes
	end)
	local lines, times, bytes = {}, 0, 0
	for index, entry in ipairs(list) do
		times += entry.times
		bytes += entry.bytes
		if index <= TOP then
			lines[index] = string.format("%s: %.1f a second, %.2f KB", entry.name, entry.times / seconds, entry.bytes / 1024 / seconds)
		end
	end
	return { list = lines, perSecond = math.round(times / seconds * 10) / 10, kbPerSecond = math.round(bytes / 1024 / seconds * 100) / 100 }
end
for name, sum in engine do
	-- A client of Studio on Windows reports 0 for all it receives.
	engine[name] = if sum == 0 and not SERVER and name:find("eceived") then "unavailable" else math.round(sum / beats * 100) / 100
end
return { framesPerSecond = math.round(beats / seconds), engine = engine, remotes = listed(remotes), changes = if SERVER then listed(changes) else nil }
