local fs = require("@lune/fs")
local serde = require("@lune/serde")
local luau = require("@lune/luau")

local Performance = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgePerformance.module.luau"))()
local MicroProfiler = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeMicroProfiler.module.luau"))()

-- Studio's side of the MicroProfiler: slot 4 holds someone's capture, the first
-- start is refused, and a recording of 20 earlier frames is in its slot two
-- frames after it was ended.
local function studioProfiler(sent)
	local slots, target, ending, refused = { 0, 0, 0, 9 }, nil, nil, false
	return {
		GetDataSize = function(_, slot)
			if ending then
				ending -= 1
				if ending == 0 then
					slots[target], target, ending = 4 * 1024 * 1024, nil, nil
				end
			end
			return slots[slot]
		end,
		GetDataInRange = function(_, slot, offset, length, part)
			assert(slot == 3 and offset + length <= slots[3])
			buffer.fill(part, 0, 7)
			return length
		end,
		ProcessCommand = function(_, request, _, _, response)
			local command = buffer.readu16(request, 8)
			buffer.copy(response, 0, request, 0, 32)
			table.insert(sent, command)
			if command == 10004 then
				buffer.writeu32(response, 32, if target then 1 else 0)
				buffer.writeu32(response, 36, 20)
				return 60
			elseif command == 10006 and not refused then
				refused = true
				return 33
			elseif command == 10006 then
				target = buffer.readu32(request, 32)
			elseif command == 10002 then
				ending = 2
			elseif command == 60 then
				slots[buffer.readu32(request, 32)] = 0
			end
			buffer.writeu8(response, 32, 1)
			return 33
		end,
	}
end

-- 30 frames of 10 ms and one of 200 ms, in which Core.step took 90 ms, 60 of
-- them in an engine call, and a plugin took 50 ms. The profiler goes on from an
-- earlier session, in which Core.step took 10 ms and Old 2 s.
local function profile(main, step, raycast, tool)
	return serde.encode("json", {
		Categories = { { Name = "Heartbeat", NodeId = 1 } },
		Nodes = {
			{ TotalDuration = main + step + tool + 2000000, FunctionIds = { 1, 4, 5 }, NodeIds = { 2, 5, 6 } },
			{ TotalDuration = main + step, FunctionIds = { 2 }, NodeIds = { 3 } },
			{ TotalDuration = step, FunctionIds = { 3 }, NodeIds = { 4 } },
			{ TotalDuration = raycast },
			{ TotalDuration = tool },
			{ TotalDuration = 2000000 },
		},
		Functions = {
			{ Source = "ServerScriptService.Main", Line = 4 },
			{ Source = "ServerScriptService.Core", Name = "step", Line = 21 },
			{ Source = "[C]", Name = "Raycast" },
			{ Source = "user_Tool.rbxm.Tool", Line = 1, Flags = 2 },
			{ Source = "ServerScriptService.Old", Line = 1 },
		},
	})
end
local REPORTS = { profile(0, 10000, 0, 0), profile(3100, 100000, 60000, 50000) }

for side, answers in { server = true, client = false } do
	local now, deliver, calls, sent = 0, nil, {}, {}
	local handlers = { Heartbeat = {}, RenderStepped = {} }
	local function signal(name)
		return { Connect = function(_, handler)
			handlers[name][handler] = true
			return { Disconnect = function() handlers[name][handler] = nil end }
		end }
	end
	local function fire(name, delta)
		for handler in table.clone(handlers[name]) do handler(delta) end
	end
	local function listening() return next(handlers.Heartbeat) ~= nil or next(handlers.RenderStepped) ~= nil end
	local reports = table.clone(REPORTS)
	local later = {}
	local profiler = setmetatable({
		OnNewData = { Connect = function(_, handler)
			deliver = handler
			return { Disconnect = function() deliver = nil end }
		end },
	}, { __index = function(_, method)
		return function(_, player)
			table.insert(calls, method)
			assert((player ~= nil) == (side == "client"), `{method} names its player`)
			if answers and method == "ServerRequestData" then deliver(player, table.remove(reports, 1)) end
		end
	end })
	local stats = {
		HeartbeatTime = 0.004, PhysicsStepTime = 0.001, DataReceiveKbps = 0, PhysicsReceiveKbps = 0, DataSendKbps = 2, FrameTime = 0.01, MemoryTrackingEnabled = true,
		GetTotalMemoryUsageMb = function() return 3000 end,
		GetMemoryUsageMbForTag = function(_, tag) return tag.mb end,
	}
	local studio = studioProfiler(sent)
	local api = Performance.create({
		client = side == "client", edit = false, runtimeId = side, clock = function() return now end,
		stats = stats, memoryTags = { { Name = "Script", mb = 5 }, { Name = "LuaHeap", mb = 900 } },
		scriptMemoryKb = function() return 17 * 1024 end,
		runService = {
			Heartbeat = signal("Heartbeat"), RenderStepped = signal("RenderStepped"),
			IsRunning = function() return true end,
		},
		viewport = function() return "1153x520, quality 21" end,
		pings = function() return { Ann = 120 } end,
		scriptProfiler = function() return profiler end,
		trace = MicroProfiler.create(function() return studio end, function() return now end, function() now += 0.01 end),
		isGame = function(source) return string.find(source, "^ServerScriptService") ~= nil end,
		encodeBuffer = function(part) return part end,
		localPlayer = function() return "Ann" end,
		decode = function(text) return serde.decode("json", text) end,
		newId = function() return "one" end, timestamp = function() return "now" end,
		delay = function(_, callback)
			local timer = coroutine.create(callback)
			table.insert(later, timer)
			return timer
		end,
		cancel = function(timer) assert(timer ~= coroutine.running(), "cannot cancel thread") end,
		heapProfiler = function() return { ServerRequestDataAsync = function() return "{}" end } end,
		spawn = function(callback, ...) callback(...) end,
		wait = function() now += 0.5 end,
	})
	assert(not pcall(api.stop, {}), "nothing was measured yet")
	local started = api.start({ seconds = 5 })
	assert(started.captureId == "one" and started.state == "recording")
	assert(not pcall(api.start, {}), "one capture at a time")
	for frame = 1, 31 do
		local delta = if frame == 20 then 0.2 else 0.01
		now += delta
		-- Only the client has a window, and Studio holds this one back.
		if frame % 4 == 0 then fire("RenderStepped", delta) end
		fire("Heartbeat", delta)
	end
	local wrong, problem = pcall(api.stop, { captureId = "two" })
	assert(not wrong and string.find(problem, "holds capture one, not two", 1, true), problem)
	local result = api.stop({})
	local measured = result.measured
	if side == "client" then
		assert(measured.held.drawn == 14 and measured.held.fps == 62 and measured.viewport == "1153x520, quality 21")
	else
		assert(measured.held == nil and measured.viewport == nil)
	end
	assert(not listening(), "the count ends with the capture")
	assert(measured.heartbeat.fps == 62 and measured.heartbeat.p50Ms == 10 and measured.heartbeat.maxMs == 200)
	assert(measured.luauMb == 17 and measured.totalMb == 3000 and measured.pingMs.Ann == 120 and measured.traceMissing == nil and measured.earlierFrames == 20, measured.traceMissing)
	assert(result.bytes == 4 * 1024 * 1024 and buffer.len(result.data) == 3 * 1024 * 1024 and result.nextPage == 2)
	local last = api.page({ captureId = "one", page = 2 })
	assert(buffer.len(last.data) == 1024 * 1024 and last.nextPage == nil and not pcall(api.page, { captureId = "one", page = 3 }))
	assert(string.find(calls[#calls], "Stop$"), "the profiler ends with the capture")
	if answers then
		local core, main = table.unpack(measured.scripts)
		assert(#measured.scripts == 2 and core.script == "ServerScriptService.Core" and core.ms == 2.903)
		assert(core.functions[1] == "step:21 2.903" and main.functions[1] == "anonymous:4 0.1")
	else
		assert(measured.scripts == nil and string.find(measured.scriptsMissing, "did not answer", 1, true))
	end
	api.start({ seconds = 5 })
	api.cleanup()
	assert(not listening(), "a capture that is dropped stops counting")
	assert(sent[#sent] == 60 and table.find(sent, 20) and table.find(sent, 10), "the slot is free again")
	assert(api.heap({ target = "server" }).bytes == 2 and api.page({ captureId = "one", page = 1 }).ok)
	assert(coroutine.resume(later[#later]))
	assert(not pcall(api.page, { captureId = "one", page = 1 }), "a report is dropped after a minute")
	local snapshot = api.snapshot()
	assert(snapshot.timingsMs.HeartbeatTime == 4 and snapshot.timingsMs.FrameTime == nil)
	local received = string.find(serde.encode("json", snapshot.unavailable), "does not measure here what this client receives", 1, true)
	assert(snapshot.counters.DataSendKbps == 2 and (snapshot.counters.DataReceiveKbps == nil) == (side == "client"))
	assert((received ~= nil) == (side == "client"), "render numbers a server lacks are named once")
end
print("Performance: one capture brings the recording, the heartbeat and the scripts")

local function named(path, values)
	values.GetFullName = function()
		return path
	end
	return values
end
local MB = 1024 * 1024
local held = {
	NonHumanoid = { { TextureId = "https://assetdelivery.roblox.com/v1/asset?id=7", MemoryInBytes = 2 * MB } },
	NonHumanoidOrphaned = { { TextureId = "rbxassetid://8", MemoryInBytes = 3 * MB } },
	Humanoid = { { TextureId = "TexComp C[a]", MemoryInBytes = MB }, { TextureId = "TexComp C[b]", MemoryInBytes = MB } },
}
local kinds = {}
for name in held do
	table.insert(kinds, { Name = name })
end
local Assets = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeAssets.module.luau"), {
	environment = {
		Enum = { DeveloperMemoryTag = {}, TextureQueryType = { GetEnumItems = function() return kinds end } },
	},
})()
local size = { X = 1, Y = 2, Z = 3 }
local instances = {
	Decal = { named("Workspace.Sign.Decal", { Texture = "http://www.roblox.com/asset/?id=7" }), named("Workspace.Wall.Decal", { Texture = "rbxassetid://7" }) },
	MeshPart = {
		named("Workspace.Rock", { MeshId = "rbxassetid://20", TextureID = "", MeshSize = size }),
		named("Workspace.Stone", { MeshId = "rbxassetid://21", TextureID = "", MeshSize = size }),
		named("Workspace.Tree", { MeshId = "rbxassetid://22", TextureID = "", MeshSize = { X = 4, Y = 4, Z = 4 } }),
	},
}
local services = {
	Stats = {
		GetPaginatedMemoryByTexture = function(_, kind) return { Results = held[kind.Name], TotalCount = #held[kind.Name] } end,
		GetMemoryUsageMbForTag = function() return 5 end,
	},
	SceneAnalysisService = {
		GetAudioMemoryAsync = function() return { Size = 0, Children = { { AssetId = "rbxassetid://30", Size = 2048, Owners = { { Name = "Horn" }, { Name = "Bell" } } } } } end,
		GetAnimationMemoryAsync = function() return { Size = 0 } end,
	},
}
local listed = Assets.list({
	GetService = function(_, name) return services[name] end,
	QueryDescendants = function(_, class) return instances[class] or {} end,
}, 5)
assert(listed.textures.count == 3 and listed.textures.mb == 7 and listed.textures.shownByNothingMb == 3)
assert(listed.textures.largest[1] == "3.0 MB rbxassetid://8: shown by nothing now, named by no instance", listed.textures.largest[1])
assert(table.find(listed.textures.largest, "2.0 MB rbxassetid://7: shown, named by Workspace.Sign.Decal and 1 more"))
assert(table.find(listed.textures.largest, "2.0 MB textures combined for characters: 2"))
assert(listed.meshes.count == 3 and listed.meshes.sameSize == 1)
assert(listed.meshes.perhapsOneMesh[1] == "2 IDs for size 1.000, 2.000, 3.000: rbxassetid://20 of Workspace.Rock; rbxassetid://21 of Workspace.Stone")
assert(listed.sounds.largest[1] == "2.0 KB rbxassetid://30: Horn and 1 more" and listed.animations.count == 0)
print("Assets: each is named once, with its memory and its users")

-- A second in which a remote arrives 60 times and two parts of one name move,
-- after what the remote had kept for its first listener.
for side, server in { server = true, client = false } do
	local now, connected = 0, {}
	local function signal(name)
		return { Connect = function(_, handler)
			connected[name] = handler
			return { Disconnect = function() connected[name] = nil end }
		end }
	end
	local under = {}
	local function thing(root, path, class, values)
		values.ClassName = class
		values.GetFullName = function() return path end
		values.IsA = function(_, asked) return asked == class end
		values.IsDescendantOf = function(_, home) return home == under[root] end
		values.GetAttributes = function() return values.attributes or {} end
		return values
	end
	local shots = thing("ReplicatedStorage", "ReplicatedStorage.Shots", "RemoteEvent", { OnServerEvent = signal("arrives"), OnClientEvent = signal("arrives") })
	local zombies = {
		thing("Workspace", "Workspace.Zombie", "Part", { CFrame = "CFrame", Position = "Vector3", attributes = { State = "idle" }, AttributeChanged = signal("attribute"),
			GetAttribute = function() return "walking" end }),
		thing("Workspace", "Workspace.Zombie", "Part", { CFrame = "CFrame" }),
	}
	local stored = thing("ServerStorage", "ServerStorage.Zombie", "Part", { CFrame = "CFrame" })
	local place = setmetatable({
		GetService = function(self, name) return self[name] end,
		ItemChanged = signal("changed"), DescendantAdded = signal("added"),
		RunService = { IsServer = function() return server end, Heartbeat = signal("beat") },
		EncodingService = { CompressBuffer = function(_, sent) return buffer.create(math.ceil(buffer.len(sent) / 4)) end },
		Stats = { DataReceiveKbps = 0, DataSendKbps = 12.5, PhysicsReceiveKbps = 0, PhysicsSendKbps = 3 },
		ReflectionService = { GetPropertiesOfClass = function()
			return { { Name = "CFrame", Permits = { Write = 1 } }, { Name = "Position", Permits = { Write = 1 } }, { Name = "Mass", Permits = {} } }
		end },
	}, { __index = function(self, name)
		under[name] = { QueryDescendants = function(_, query)
			return if name == "Workspace" and query == "Instance" then zombies
				elseif name == "ReplicatedStorage" and query ~= "Instance" then { shots }
				else {}
		end, GetPlayers = function() return { { Name = "Ann", GetNetworkPing = function() return 0.1204 end } } end }
		self[name] = under[name]
		return under[name]
	end })
	local kinds = { CFrame = true, Vector3 = true }
	local traffic = luau.load("local TOP, SECONDS = 5, 1 " .. fs.readFile("tools/renium/src/studio/automation/monitor/traffic.luau"), {
		environment = {
			game = place, os = { clock = function() return now end }, Enum = { CompressionAlgorithm = {} },
			typeof = function(value) return if kinds[value] then value elseif type(value) == "table" and value.ClassName then "Instance" else type(value) end,
			task = { wait = function(seconds)
				local function arrive()
					local sent = { buffer.create(388), "Vector3", { 1, 2 } }
					if server then connected.arrives("Ann", table.unpack(sent)) else connected.arrives(table.unpack(sent)) end
				end
				if not seconds then
					for _ = 1, 40 do arrive() end
					return
				end
				for beat = 1, 60 do
					now += seconds / 60
					if beat > 48 then place.Stats.DataSendKbps = 40 end
					connected.beat()
					arrive()
					for _, item in if server then { zombies[1], zombies[2], stored } else {} do
						connected.changed(item, "CFrame")
						connected.changed(item, "Position")
						connected.changed(item, "Mass")
					end
				end
				if server then connected.attribute("State") end
			end },
		},
	})()
	assert(next(connected) == nil, "nothing listens on")
	assert(traffic.remotes.list[1] == "ReplicatedStorage.Shots: 60.0 a second, 134 bytes each, 7.85 KB a second", traffic.remotes.list[1])
	local away, here = if server then "ToClient" else "ToServer", if server then "ToServer" else "ToClient"
	assert(traffic.engine[`data{away}`].kbPerSecond == 18 and traffic.engine[`data{away}`].most == 40 and traffic.engine[`physics{away}`].most == 3)
	assert(traffic.engine[`data{here}`] == nil, "what is not measured is not zero")
	if server then
		assert(#traffic.changes.list == 2 and traffic.changes.list[1] == "Workspace.Zombie.CFrame: 120.0 a second, 24 bytes each, 2.81 KB a second", traffic.changes.list[1])
		assert(traffic.changes.list[2] == "Workspace.Zombie attribute State: 1.0 a second, 20 bytes each, 0.02 KB a second", traffic.changes.list[2])
		assert(traffic.pingMs.Ann == 120 and traffic.framesPerSecond == 60)
	else
		assert(traffic.changes == nil and traffic.pingMs == nil)
	end
end
print("Traffic: remotes and changes by name, with the connection's own rates and pings")

do
	local shared, parts, look = {}, {}, nil
	local function standing(count, home, name)
		local parent = { GetFullName = function() return home end }
		for _ = 1, count do
			parts[#parts + 1] = { ClassName = "Part", Name = name or "Part", Parent = parent }
		end
	end
	local function counted(number)
		return luau.load(`local LOOK = {number} {look}`, { environment = {
			shared = shared,
			game = { GetService = function(_, name)
				return { GetDescendants = function() return if name == "Workspace" then parts else {} end }
			end },
		} })()
	end
	look = fs.readFile("tools/renium/src/studio/automation/monitor/instances.luau")
	standing(9, "Workspace.Slow")
	standing(400, "Workspace.Map")
	assert(counted(1) == nil)
	standing(21, "Workspace.Slow")
	standing(15, "Workspace.Shots")
	assert(counted(2) == nil)
	standing(10, "Workspace.Shots")
	standing(30, "Workspace.Late")
	standing(30, "Workspace.Runs", "__ReniumClientRunner_9")
	standing(30, "Workspace.Runs.__ReniumClientRunner_9")
	local grown = counted(3)
	assert(grown.was["Part in Workspace.Shots"] == 0 and grown.half["Part in Workspace.Shots"] == 15 and grown.now["Part in Workspace.Shots"] == 25)
	assert(grown.half["Part in Workspace.Late"] == 0 and grown.now["Part in Workspace.Late"] == 30)
	assert(grown.was["Part in Workspace.Slow"] == 9 and grown.now["Part in Workspace.Slow"] == 30 and grown.now["Part in Workspace.Map"] == nil)
	assert(grown.now["Part in Workspace.Runs"] == nil and grown.now["Part in Workspace.Runs.__ReniumClientRunner_9"] == nil, "what runs the chunk is not the game's")
	assert(next(shared) == nil, "nothing stays in the game")
end
print("Instances: what grew is counted before it is left out")
