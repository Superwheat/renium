local fs = require("@lune/fs")
local serde = require("@lune/serde")
local luau = require("@lune/luau")

local Performance = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgePerformance.module.luau"))()
local MicroProfiler = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeMicroProfiler.module.luau"))()

-- Studio's side of the MicroProfiler: slot 4 holds someone's capture, the first
-- start is refused, and a recording that has 20 frames in frame 500 is in its
-- slot two frames after it was ended.
local function studioProfiler(sent)
	local slots, target, ending, refused = { 0, 0, 0, 9 }, nil, nil, false
	return {
		frames = 20,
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
		ProcessCommand = function(self, request, _, _, response)
			local command = buffer.readu16(request, 8)
			buffer.copy(response, 0, request, 0, 32)
			table.insert(sent, command)
			if command == 10004 then
				buffer.writeu32(response, 32, if target then 1 else 0)
				buffer.writeu32(response, 36, self.frames)
				buffer.writeu32(response, 40, 500)
				return 60
			elseif command == 10006 and not refused then
				refused = true
				return 33
			elseif command == 10006 then
				target = buffer.readu32(request, 32)
			elseif command == 10002 then
				ending, self.ended = 2, self.frames
			elseif command == 70 then
				self.buffers = buffer.readu32(request, 32)
			elseif command == 60 then
				slots[buffer.readu32(request, 32)] = 0
			end
			buffer.writeu8(response, 32, 1)
			return 33
		end,
	}
end

-- 30 frames of 10 ms and one of 200 ms, in which Core.step took 90 ms, 60 of
-- them in an engine call, and Core.load 6.2 ms, and a plugin took 50 ms. The profiler goes on from an
-- earlier session, in which Core.step took 10 ms and Old 2 s.
local function profile(main, step, raycast, tool, load)
	return serde.encode("json", {
		Categories = { { Name = "Heartbeat", NodeId = 1 } },
		Nodes = {
			{ TotalDuration = main + step + tool + load + 2000000, FunctionIds = { 1, 4, 5, 6 }, NodeIds = { 2, 5, 6, 7 } },
			{ TotalDuration = main + step, FunctionIds = { 2 }, NodeIds = { 3 } },
			{ TotalDuration = step, FunctionIds = { 3 }, NodeIds = { 4 } },
			{ TotalDuration = raycast },
			{ TotalDuration = tool },
			{ TotalDuration = 2000000 },
			{ TotalDuration = load },
		},
		Functions = {
			{ Source = "ServerScriptService.Main", Line = 4 },
			{ Source = "ServerScriptService.Core", Name = "step", Line = 21 },
			{ Source = "[C]", Name = "Raycast" },
			{ Source = "user_Tool.rbxm.Tool", Line = 1, Flags = 2 },
			{ Source = "ServerScriptService.Old", Line = 1 },
			{ Source = "ServerScriptService.Core", Name = "load", Line = 2 },
		},
	})
end
local REPORTS = { profile(0, 10000, 0, 0, 0), profile(3100, 100000, 60000, 50000, 6200) }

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
	local luauHeap = { Name = "LuaHeap", mb = 0 }
	local api = Performance.create({
		client = side == "client", edit = false, runtimeId = side, clock = function() return now end,
		stats = stats, memoryTags = { { Name = "Script", mb = 5 }, luauHeap },
		scriptMemoryKb = function() return 17 * 1024 end,
		runService = {
			Heartbeat = signal("Heartbeat"), RenderStepped = signal("RenderStepped"),
			IsRunning = function() return true end,
		},
		viewport = function() return "1153x520, quality 21" end,
		serverTime = function() return 500 + now end,
		pings = function() return { Ann = 120 } end,
		scriptProfiler = function() return profiler end,
		trace = MicroProfiler.create(function() return studio end, function() return now end, function() now += 0.01 end),
		isGame = function(source) return string.find(source, "^ServerScriptService") ~= nil end,
		encodeBuffer = function(part) return part end,
		localPlayer = function() return "Ann" end,
		decode = function(text) return serde.decode("json", text) end,
		newId = function() return "one" end, timestamp = function() return "now" end, unixMs = function() return 1000 + now * 1000 end,
		delay = function(_, callback)
			local timer = coroutine.create(callback)
			table.insert(later, timer)
			return timer
		end,
		cancel = function(timer) assert(timer ~= coroutine.running(), "cannot cancel thread") end,
		heapProfiler = function() return {
			ServerRequestDataAsync = function() return "{}" end,
			ClientRequestDataAsync = function(_, player) return `of {player}` end,
		} end,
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
	for _ = 1, 5 do
		now += 0.07
		fire("Heartbeat", 0.07)
	end
	assert(not listening(), "the count ends with the frames after the capture")
	assert(math.round(measured.heartbeat.fps) == 58 and measured.heartbeat.p50Ms == 10 and measured.heartbeat.maxMs == 200)
	assert(measured.luauMb == 17 and measured.totalMb == 3000 and measured.pingMs.Ann == 120 and measured.traceMissing == nil and measured.firstFrame == 500, measured.traceMissing)
	assert(measured.startedAt < 2000, "it says when the recording began")
	local began, ended = measured.recorder.began, measured.recorder.ended
	assert(began.from == 500 and began.longestMs == 30 and math.abs(ended.from - 500.52) < 0.001 and ended.longestMs >= 70 and measured.recorder.read >= ended.from, `and how long the recorder held frames up around it: {serde.encode("json", measured.recorder)}`)
	assert(result.bytes == 4 * 1024 * 1024 and buffer.len(result.data) == 3 * 1024 * 1024 and result.nextPage == 2)
	local taken, why = pcall(api.stop, {})
	assert(not taken and string.find(why, "no recording has started since", 1, true) and string.find(why, "--capture one", 1, true), why)
	assert(api.stop({ captureId = "one" }).bytes == result.bytes, "it is read again by its name")
	local last = api.page({ captureId = "one", page = 2 })
	assert(buffer.len(last.data) == 1024 * 1024 and last.nextPage == nil and not pcall(api.page, { captureId = "one", page = 3 }))
	assert(string.find(calls[#calls], "Stop$"), "the profiler ends with the capture")
	if answers then
		local core, main = table.unpack(measured.scripts)
		assert(#measured.scripts == 2 and core.script == "ServerScriptService.Core" and core.ms == 3.103)
		assert(core.functions[1] == "step:21 2.903" and core.functions[2] == "load:2 0.2" and main.functions[1] == "anonymous:4 0.1")
	else
		assert(measured.scripts == nil and string.find(measured.scriptsMissing, "did not answer", 1, true))
	end
	local commands = #sent
	api.start({ seconds = 5, scriptsOnly = true })
	assert(string.find(calls[#calls], "RequestData$") and not table.find(sent, 10006, commands + 1), "no recording is made beside the scripts")
	api.cleanup()
	api.start({ seconds = 5 })
	for _ = 1, 20 do
		now += 0.01
		fire("Heartbeat", 0.01)
	end
	assert(coroutine.resume(later[#later]))
	now += 60
	assert(api.stop({}).measured.seconds < 1, "a capture ends by itself after its seconds")
	api.start({ seconds = 5 })
	api.cleanup()
	for _ = 1, 5 do
		fire("Heartbeat", 0.01)
	end
	assert(not listening(), "a capture that is dropped stops counting")
	assert(sent[#sent] == 60 and table.find(sent, 20) and table.find(sent, 10), "the slot is free again")
	assert(api.heap({ target = "server" }).bytes == 2 and api.page({ captureId = "one", page = 1 }).ok)
	local ofClient, heap = pcall(api.heap, { target = "client" })
	assert(ofClient == (side == "client") and (not ofClient or buffer.tostring(heap.data) == "of Ann"), "a client reports itself")
	assert(coroutine.resume(later[#later]))
	assert(not pcall(api.page, { captureId = "one", page = 1 }), "a report is dropped after a minute")
	assert(string.find(api.snapshot({}).memory.studioProcess.largestMb, "^not counted yet"))
	luauHeap.mb = 900
	local snapshot = api.snapshot({})
	assert(snapshot.memory.studioProcess.largestMb.LuaHeap == 900)
	snapshot = api.snapshot({ undrawn = "nothing was drawn" })
	assert(string.find(snapshot.unavailable, "^nothing was drawn") and snapshot.timingsMs.RenderCPUFrameTime == nil)
	snapshot = api.snapshot({})
	assert(snapshot.timingsMs.HeartbeatTime == 4 and snapshot.timingsMs.FrameTime == nil)
	local received = string.find(serde.encode("json", snapshot.unavailable), "does not measure here what this client receives", 1, true)
	assert(snapshot.counters.DataSendKbps == 2 and (snapshot.counters.DataReceiveKbps == nil) == (side == "client"))
	assert((received ~= nil) == (side == "client"), "render numbers a server lacks are named once")
end
for interval, ended in { [10] = 20, [500] = 28 } do
	local studio, now = studioProfiler({}), 0
	local trace = MicroProfiler.create(function() return studio end, function() return now end, function()
		now += 0.01
		studio.frames += 1
	end)
	trace.start()
	assert(studio.buffers == 256, "a busy thread gets more than the buffer it has by default")
	studio.frames = 20
	trace.stop(table.create(20, interval))
	assert(studio.buffers == 0, "the memory of the buffers is given back")
	assert(studio.ended == ended, "the last frames are waited for when they were long")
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
local none = {}
local hill = { ClassName = "EditableMesh", GetVertices = function() return table.create(5000, 1) end, GetFaces = function() return table.create(9000, 1) end }
local map = { ClassName = "EditableImage", Size = { X = 512, Y = 256 } }
local instances = {
	Decal = { named("Workspace.Sign.Decal", { TextureContent = none, Texture = "http://www.roblox.com/asset/?id=7" }), named("Workspace.Wall.Decal", { TextureContent = none, Texture = "rbxassetid://7" }) },
	MeshPart = {
		named("Workspace.Rock", { MeshContent = none, TextureContent = none, MeshId = "rbxassetid://20", TextureID = "", MeshSize = size }),
		named("Workspace.Stone", { MeshContent = none, TextureContent = none, MeshId = "rbxassetid://21", TextureID = "", MeshSize = size }),
		named("Workspace.Tree", { MeshId = "rbxassetid://22", TextureID = "", MeshContent = none, TextureContent = none, MeshSize = { X = 4, Y = 4, Z = 4 } }),
		named("Workspace.Hill", { MeshId = "", TextureID = "", MeshSize = size, MeshContent = { Object = hill }, TextureContent = { Object = map } }),
		named("Workspace.Sent", { MeshId = "", TextureID = "", MeshSize = size, TextureContent = none,
			MeshContent = { Object = { ClassName = "EditableMesh", GetVertices = function() error("can't be used on the client") end } } }),
		named("Workspace.Hill2", { MeshId = "", TextureID = "", MeshSize = size, MeshContent = { Object = hill }, TextureContent = none }),
	},
}
local services = {
	Stats = {
		GetPaginatedMemoryByTexture = function(_, kind) return { Results = held[kind.Name], TotalCount = #held[kind.Name] } end,
		GetMemoryUsageMbForTag = function() return 5 end,
	},
	LogService = { GetLogHistory = function()
		return {
			{ message = "Failed to create empty EditableMesh that was requested due to reaching memory budget limits." },
			{ message = "Failed to create a round" },
		}
	end },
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
local made = listed.made
assert(made.count == 2 and made.largest[1] == "2.9 MB mesh of 5000 vertices, 9000 triangles: Workspace.Hill and 1 more", made.largest[1])
assert(made.largest[2] == "0.5 MB image of 512x256: Workspace.Hill" and string.find(made.refused, "^1 times this client had no memory left"), made.largest[2])
assert(made.ofTheServer == "Workspace.Sent: meshes the server made; a client draws them as a plain box, so make them on the client", made.ofTheServer)
print("Assets: each is named once, with its memory and its users")

-- A view of 20 rocks, a pane of glass, a blur, dust and a lamp whose shadows
-- take the graphics card long. Each part is a draw call of 10 triangles and
-- takes the processor 0.1 ms. Whatever happens, all of it is shown again.
for _, breaks in { false, true } do
	local now, frame, first, animates, beat, deferred = 0, 0, nil, nil, nil, {}
	local parents = { MeshPart = "BasePart", Part = "BasePart", BlurEffect = "PostEffect", PointLight = "Light" }
	local function thing(class, name, children, values)
		values = values or {}
		values.ClassName, values.Name, values.children = class, name, children or {}
		values.IsA = function(_, asked) return asked == class or asked == parents[class] end
		values.GetFullName = function() return if values.Parent then `{values.Parent:GetFullName()}.{name}` else name end
		values.GetChildren = function() return values.children end
		values.IsDescendantOf = function() return true end
		values.FindFirstChildOfClass = function(_, asked)
			for _, child in values.children do
				if child.ClassName == asked then return child end
			end
			return nil
		end
		values.FindFirstChildWhichIsA = function() return nil end
		values.QueryDescendants = function(_, classes)
			local found = {}
			for _, child in values.children do
				if table.find(string.split(classes, ", "), child.ClassName) or table.find(string.split(classes, ", "), parents[child.ClassName] or "") then
					table.insert(found, child)
				end
				table.move(child:QueryDescendants(classes), 1, 100, #found + 1, found)
			end
			return found
		end
		for _, child in values.children do child.Parent = values end
		return values
	end
	-- Three numbers are all the arithmetic that boxes need.
	local Vector3 = {}
	local function vector(x, y, z)
		return setmetatable({ X = x, Y = y, Z = z, Magnitude = math.sqrt(x * x + y * y + z * z) }, Vector3)
	end
	local function each(with)
		return function(a, b)
			if type(b) ~= "table" then b = { X = b, Y = b, Z = b } end
			return vector(with(a.X, b.X), with(a.Y, b.Y), with(a.Z, b.Z))
		end
	end
	Vector3.__add, Vector3.__sub = each(function(a, b) return a + b end), each(function(a, b) return a - b end)
	Vector3.__mul, Vector3.__div = each(function(a, b) return a * b end), each(function(a, b) return a / b end)
	Vector3.__index = { Min = each(math.min), Max = each(math.max), Abs = function(self) return self:Max(self * -1) end }
	Vector3.new, Vector3.zero = vector, vector(0, 0, 0)
	local near = vector(50, 0, 50)
	local at = { Position = near, XVector = vector(1, 0, 0), YVector = vector(0, 1, 0), ZVector = vector(0, 0, 1) }
	local function part(name, transparency, material)
		return thing("Part", name, {}, { Transparency = transparency, LocalTransparencyModifier = 0, Position = near, CFrame = at, Size = vector(4, 4, 4), Shape = { Name = "Block" }, Material = { Name = material } })
	end
	local rocks = {}
	for index = 1, 20 do rocks[index] = part(`Rock{index}`, 0, "Slate") end
	-- Dust without a size is still counted, until it is cleared.
	local cleared = false
	local dust = thing("ParticleEmitter", "Dust", {}, { Enabled = true, Size = 1, Lifetime = { Max = 0.02 }, Clear = function() cleared = true end })
	local blur = thing("BlurEffect", "Blur", {}, { Enabled = true })
	local lamp = thing("PointLight", "Lamp", {}, { Enabled = true, Shadows = true, Brightness = 1, Range = 16 })
	-- A fan can turn, which keeps the lamp awake for 30 frames, but not when a
	-- Humanoid is in its Model.
	local fan = thing("Model", "Fan", { part("Blade", 0, "Metal") })
	local stills = 0
	local turns, awake, told = false, math.huge, {}
	local function signal(name)
		return { Connect = function(_, handler)
			told[name] = handler
			return { Disconnect = function() told[name] = nil end }
		end }
	end
	local camera = { CameraType = "Custom", FieldOfView = 70, ViewportSize = { X = 1600, Y = 900 },
		CFrame = { Position = vector(0, 0, 0), PointToObjectSpace = function(_, point) return point - vector(50, 0, 100) end } }
	local place = {
		Workspace = thing("Workspace", "Workspace", { thing("Folder", "Rocks", rocks), part("Pane", 0.5, "Glass"), dust, fan }, { CurrentCamera = camera, DescendantAdded = signal("added") }),
		Lighting = thing("Lighting", "Lighting", { blur }, { GlobalShadows = true, GetSunDirection = function() return vector(0, 1, 0) end }),
		Players = { LocalPlayer = { PlayerGui = thing("PlayerGui", "PlayerGui") } },
	}
	local bulb = place.Workspace.children[2]
	bulb.children[1], lamp.Parent = lamp, bulb
	local function shown()
		local count = 0
		for _, item in place.Workspace:QueryDescendants("Part") do
			count += if item.LocalTransparencyModifier == 0 then 1 else 0
		end
		return count
	end
	place.RunService = {
		BindToRenderStep = function(_, _, _, handler) first = handler end,
		UnbindFromRenderStep = function() first = nil end,
		PreRender = { Wait = function()
			frame += 1
			assert(not breaks or frame < 60, "the round is over")
			if turns then
				if told.changed then
					told.changed(fan.children[1], "CFrame")
					told.changed(fan.children[1], "Position")
					told.changed(place.Lighting, "ClockTime")
				end
				if stills == 0 then
					awake = frame + 30
				end
			end
			animates()
			now += 0.0005
			beat()
			for _, handler in deferred do handler() end
			table.clear(deferred)
			now += 0.01 -- The display is not ready yet, which is no work.
			first()
		end },
		PreAnimation = { Connect = function(_, handler)
			animates = handler
			return { Disconnect = function() animates = nil end }
		end },
		Heartbeat = { Connect = function(_, handler)
			beat = handler
			return { Disconnect = function() beat = nil end }
		end },
	}
	place.Stats = setmetatable({}, { __index = function(_, name)
		local lit = lamp.Enabled and lamp.Shadows and frame < awake
		return if name == "RenderGPUFrameTime" then if lit then 0.005 else 0.002
			elseif name == "RenderCPUFrameTime" then shown() / 10000
			elseif name == "ShadowsDrawcallCount" then if lit then 6 else 0
			elseif name == "SceneDrawcallCount" then shown()
			elseif name == "SceneTriangleCount" then shown() * 10 + if cleared and not dust.Enabled then 0 else 100
			else 0
	end })
	local shared, later = {}, nil
	local code = fs.readFile("tools/renium/src/studio/automation/monitor/scene.luau")
	local options = {
		environment = {
			game = {
				GetService = function(_, name) return place[name] end, GetChildren = function() return { place.Workspace } end, GetFullName = function() return "Game" end,
				ItemChanged = signal("changed"), DescendantAdded = signal("new"), DescendantRemoving = signal("gone"),
			}, workspace = place.Workspace, shared = shared, Vector3 = Vector3,
			typeof = function() return "Instance" end,
			os = { clock = function() return now end, date = function() end }, Enum = { CameraType = { Scriptable = "Scriptable" }, HumanoidDisplayDistanceType = {} },
			task = { defer = function(handler) table.insert(deferred, handler) end, delay = function(_, handler) later = handler end }, Instance = { new = function(class)
				stills += if class == "Humanoid" then 1 else 0
				return { Destroy = function() stills -= 1 end }
			end },
			NumberSequence = { new = function(value) return value end },
		},
	}
	luau.load("local TIMED, DARK = true, false " .. code, options)()
	local function ask(...) return shared.reniumScene.OnInvoke(...) end
	local listed = ask("list", {})
	local numbers = {}
	for _, kind in listed.kinds do numbers[kind.name] = kind.number end
	local isWhole = #listed.things == 1 and listed.things[1].holds and listed.things[1].things == 24 and #listed.looks == 3
	assert(isWhole and numbers["Lighting.Blur"] and numbers["shadows of lights"] and numbers["transparent parts"] and numbers.particles)
	local inside = {}
	for _, inner in ask("open", listed.things[1].number).things do inside[inner.name] = inner end
	local pile = inside["Workspace.Rocks"]
	assert(pile.things == 20 and pile.holds and inside["Workspace.Pane"].things == 2)
	assert(#ask("open", pile.number).things == 0, "rocks that only count on are one thing, which is the pile itself")
	local ok, answered = pcall(ask, "without", { { pile.number }, {}, { numbers["shadows of lights"] }, { numbers.particles } })
	assert(ok ~= breaks and shown() == 22 and lamp.Shadows and dust.Size == 1 and camera.CameraType == "Custom", "all is shown again")
	assert(not beat and not first and not animates, "nothing runs between two answers")
	if breaks then
		assert(string.find(answered, "the round is over", 1, true), answered)
		continue
	end
	local function close(values, wanted)
		for index, value in wanted do
			if math.abs(values[index] - value) > 1e-6 then return false end
		end
		return true
	end
	assert(close(answered.less[1], { 2, 0, 20, 200, 0 }), "the rocks take the processor 2 ms")
	assert(close(answered.less[2], { 0, 0, 0, 0, 0 }), "nothing takes nothing")
	assert(close(answered.less[3], { 0, 3, 0, 0, 6 }) and close(answered.less[4], { 0, 0, 0, 100, 0 }))
	assert(close(answered.whole, { 2.7, 5, 22, 320, 6 }))
	assert(ask("list", { { text = "Workspace.Rocks", names = { "Workspace", "Rocks" }, numbers = {} } }).things[1].name == "Workspace.Rocks")
	local missing, why = pcall(ask, "list", { { text = "Workspace.Tree", names = { "Workspace", "Tree" }, numbers = {} } })
	turns = true
	fan.children[1].Anchored = true
	local changes = ask("changes", 0.05)
	assert(#changes.things == 1 and changes.things[1].name == "Workspace.Fan" and string.match(changes.things[1].beside, "^CFrame %d+ a second; makes these lamps draw their shadows again: Workspace.Pane.Lamp$"))
	assert(#changes.others == 1 and string.find(changes.others[1], "Lighting: ClockTime ", 1, true) and not told.changed and not told.new and not told.gone)
	local alone = ask("alone", { { changes.things[1].number }, {} })
	assert(close(alone.less[1], { 0.1, 3, 1, 10, 6 }), "a fan that turns costs its own time and the shadows of the lamp")
	assert(close(alone.less[2], { 0, 0, 0, 0, 0 }) and close(alone.whole, { 2.6, 2, 21, 310, 0 }))
	assert(shown() == 22 and not told.added and stills == 0)
	local moment = fs.readFile("tools/renium/src/studio/automation/monitor/moment.luau")
	luau.load(`local TIMED, DARK = true, false local function SINCE() end {code} {moment}`, options)()
	local seen = ask("moment", 0.1, 0.05)
	assert(#seen.steps == 2 and seen.steps[1].from == 0 and seen.steps[2].sides == 12, "a lamp and the sun have twelve sides")
	local causes, sides = {}, 0
	for _, set in seen.steps[2].sets do
		assert(#set[1] == 1)
		causes[seen.names[set[1][1] + 1][1]], sides = true, sides + set[2]
	end
	assert(sides == 12 and causes["Workspace.Fan"] and next(causes, next(causes)) == nil, "the fan is in the block of the lamp, and its shadow in the view")
	assert(string.match(seen.names[1][2], "^CFrame %d+ a second$") and not told.changed and camera.CameraType == "Custom")
	assert(not missing and string.find(why, "Workspace.Tree is not on this client: Workspace has no Tree", 1, true), why)
	turns, awake = false, math.huge
	luau.load("local TIMED, DARK = false, true " .. code, options)()
	local function isLit() return lamp.Enabled and place.Lighting.GlobalShadows end
	assert(not lamp.Enabled and not place.Lighting.GlobalShadows, "the lamps are out before anything is drawn")
	numbers = {}
	for _, kind in ask("list", {}).kinds do numbers[kind.name] = kind.number end
	assert(numbers.lights and numbers["shadows of the sun"] and numbers["shadows of lights"] and not isLit(), "what is out is listed")
	assert(ask("without", { { numbers["transparent parts"] } }, true).less[1][3] == 1 and not isLit())
	local dusty = ask("without", { { numbers.particles } }, true)
	assert(not dust.Enabled and dusty.less[1][4] == 100 and dusty.whole[4] == 320, "dust is off and counted")
	assert(ask("without", { { numbers.lights } }, false).less[1][5] == 6 and isLit() and dust.Enabled, "the lamps are lit where their shadows count")
	ask("without", { { numbers.particles } }, true)
	assert(not isLit())
	later()
	assert(isLit(), "the lamps come back when nobody asks on")
end
print("Scene: each thing is hidden by itself, and shown again whatever happens")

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
