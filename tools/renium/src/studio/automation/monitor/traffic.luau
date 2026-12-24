-- Which remotes and which changes replicate, counted on the side that receives
-- a remote and on the server for changes. Sizes are what the values take when
-- written plainly, and a buffer compressed, as the engine sends it; `engine` is
-- what really went over the connection each way.
local RunService, Stats, Reflection = game:GetService("RunService"), game:GetService("Stats"), game:GetService("ReflectionService")
local EncodingService = game:GetService("EncodingService")
local SERVER = RunService:IsServer()
local PLACES = { "Workspace", "ReplicatedStorage", "ReplicatedFirst", "Players", "Teams", "Lighting", "SoundService", "StarterGui", "StarterPack", "StarterPlayer", "TextChatService", "MaterialService" }
local connections, remotes, changes, counting = {}, {}, {}, false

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
		local length = buffer.len(value)
		if length > 16 then
			length = math.min(length, buffer.len(EncodingService:CompressBuffer(value, Enum.CompressionAlgorithm.Zstd, 1)))
		end
		return length + 2
	elseif kind == "table" and depth < 8 then
		local sum = 2
		for key, item in value do
			sum += size(item, depth + 1) + if type(key) == "number" then 0 else size(key, depth + 1)
		end
		return sum
	end
	return SIZES[kind] or 9
end

local function entryOf(list, name)
	local entry = list[name]
	if not entry then
		entry = { name = name, times = 0, bytes = 0 }
		list[name] = entry
		list[#list + 1] = entry
	end
	return entry
end
local function count(entry, bytes)
	entry.times += 1
	entry.bytes += bytes
end

local function path(instance)
	return instance:GetFullName()
end

local function listen(instance)
	if instance:IsA("RemoteEvent") or instance:IsA("UnreliableRemoteEvent") then
		local signal, entry = if SERVER then instance.OnServerEvent else instance.OnClientEvent, nil
		connections[#connections + 1] = signal:Connect(function(...)
			if not counting then
				return
			end
			local values, bytes = table.pack(...), 2
			for index = if SERVER then 2 else 1, values.n do
				bytes += size(values[index], 0)
			end
			entry = entry or entryOf(remotes, path(instance))
			count(entry, bytes)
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
			local entries = {}
			connections[#connections + 1] = instance.AttributeChanged:Connect(function(name)
				local entry = entries[name] or entryOf(changes, `{path(instance)} attribute {name}`)
				entries[name] = entry
				count(entry, size(instance:GetAttribute(name), 0) + #name + 6)
			end)
		end
	end
	local function read(instance, property)
		return instance[property]
	end
	for _, root in roots do
		for _, instance in root:QueryDescendants("Instance") do
			attributes(instance)
		end
	end
	-- The changes of each instance, so that only its first makes a name.
	local added, changed = {}, {}
	connections[#connections + 1] = game.ItemChanged:Connect(function(instance, property)
		if property == "Parent" and added[instance] then
			added[instance] = nil
		elseif typeof(instance) == "Instance" and isSent(instance.ClassName, property) and replicates(instance) then
			local ok, value = pcall(read, instance, property)
			if ok then
				local entries = changed[instance] or {}
				local entry = entries[property] or entryOf(changes, `{path(instance)}.{property}`)
				changed[instance], entries[property] = entries, entry
				count(entry, size(value, 0) + 4)
			end
		end
	end)
	connections[#connections + 1] = game.DescendantAdded:Connect(function(instance)
		listen(instance)
		if replicates(instance) then
			added[instance] = true
			attributes(instance)
			count(entryOf(changes, `new {instance.ClassName} in {path(instance.Parent)}`), 40)
		end
	end)
end
-- A remote that nothing listened to hands its whole queue to the first listener.
task.wait()
counting = true
local HERE, AWAY = if SERVER then "ToServer" else "ToClient", if SERVER then "ToClient" else "ToServer"
local RATES = { [`data{HERE}`] = "DataReceiveKbps", [`data{AWAY}`] = "DataSendKbps", [`physics{HERE}`] = "PhysicsReceiveKbps",
	[`physics{AWAY}`] = "PhysicsSendKbps" }
local sums, most, beats, samples, started, due = {}, {}, 0, 0, os.clock(), 0
connections[#connections + 1] = RunService.Heartbeat:Connect(function()
	beats += 1
	local now = os.clock()
	if now < due then
		return
	end
	due = now + 0.2
	samples += 1
	for name, member in RATES do
		local rate = Stats[member]
		sums[name] = (sums[name] or 0) + rate
		most[name] = math.max(most[name] or 0, rate)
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
			lines[index] = string.format("%s: %.1f a second, %.0f bytes each, %.2f KB a second", entry.name, entry.times / seconds, entry.bytes / entry.times,
				entry.bytes / 1024 / seconds)
		end
	end
	return { list = lines, perSecond = math.round(times / seconds * 10) / 10, kbPerSecond = math.round(bytes / 1024 / seconds * 100) / 100 }
end
local engine, pingMs = {}, {}
for name, sum in sums do
	if most[name] > 0 then
		engine[name] = { kbPerSecond = math.round(sum / samples * 100) / 100, most = math.round(most[name] * 100) / 100 }
	end
end
for _, player in if SERVER then game:GetService("Players"):GetPlayers() else {} do
	pingMs[player.Name] = math.round(player:GetNetworkPing() * 1000)
end
return { framesPerSecond = math.round(beats / seconds), engine = engine, remotes = listed(remotes), changes = if SERVER then listed(changes) else nil,
	pingMs = if SERVER then pingMs else nil }
