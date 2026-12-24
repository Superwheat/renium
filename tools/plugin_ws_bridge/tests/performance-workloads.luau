local fs = require("@lune/fs")
local serde = require("@lune/serde")
local luau = require("@lune/luau")

local Performance = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgePerformance.module.luau"))()

-- 30 frames of 10 ms and one of 200 ms, in which Core.step took 90 ms, 60 of
-- them in an engine call, and a plugin took 50 ms.
local PROFILE = serde.encode("json", {
	Categories = { { Name = "Heartbeat", NodeId = 1 } },
	Nodes = {
		{ TotalDuration = 143100, FunctionIds = { 1, 4 }, NodeIds = { 2, 5 } },
		{ TotalDuration = 93100, FunctionIds = { 2 }, NodeIds = { 3 } },
		{ TotalDuration = 90000, FunctionIds = { 3 }, NodeIds = { 4 } },
		{ TotalDuration = 60000 },
		{ TotalDuration = 50000 },
	},
	Functions = {
		{ Source = "ServerScriptService.Main", Line = 4, TotalDuration = 93100 },
		{ Source = "ServerScriptService.Core", Name = "step", Line = 21, TotalDuration = 90000 },
		{ Source = "[C]", Name = "Raycast", TotalDuration = 60000 },
		{ Source = "user_Tool.rbxm.Tool", Line = 1, Flags = 2, TotalDuration = 50000 },
	},
})

for side, answers in { server = true, client = false } do
	local now, deliver, calls = 0, nil, {}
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
			if answers and method == "ServerRequestData" then deliver(player, PROFILE) end
		end
	end })
	local stats = {
		HeartbeatTime = 0.004, PhysicsStepTime = 0.001, FrameTime = 0.01, MemoryTrackingEnabled = true,
		GetTotalMemoryUsageMb = function() return 3000 end,
		GetMemoryUsageMbForTag = function(_, tag) return tag.mb end,
	}
	local api = Performance.create({
		client = side == "client", edit = false, runtimeId = side, clock = function() return now end,
		stats = stats, memoryTags = { { Name = "Script", mb = 5 }, { Name = "LuaHeap", mb = 900 } },
		scriptMemoryKb = function() return 17 * 1024 end,
		runService = {
			Heartbeat = signal("Heartbeat"), RenderStepped = signal("RenderStepped"),
			IsRunning = function() return true end,
		},
		viewport = function() return "1153x520, quality 21" end,
		scriptProfiler = function() return profiler end,
		localPlayer = function() return "Ann" end,
		decode = function(text) return serde.decode("json", text) end,
		newId = function() return "one" end, timestamp = function() return "now" end,
		delay = function(_, callback) table.insert(later, callback) end, cancel = function() end,
		spawn = function(callback, ...) callback(...) end,
		wait = function() for _, callback in later do callback() end end,
	})
	assert(not pcall(api.read, {}), "nothing was measured yet")
	local started = api.start({ seconds = 5 })
	assert(started.captureId == "one" and started.columns == nil)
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
	assert(result.state == "complete" and result.frameCount == 31 and result.fps == 62, `{result.fps} fps`)
	if side == "client" then
		assert(result.held.drawn == 14 and result.held.fps == 62 and result.viewport == "1153x520, quality 21")
	else
		assert(result.held == nil and result.viewport == nil)
	end
	assert(next(handlers.Heartbeat) == nil and next(handlers.RenderStepped) == nil, "the count ends with the capture")
	assert(result.heartbeatMs.p50 == 10 and result.heartbeatMs.max == 200)
	assert(result.slowestFrames[1].frame == 20 and result.slowestFrames[1].HeartbeatTimeMs == 4)
	assert(result.memory.luauMb == 17 and result.memory.studioProcess.largestMb.LuaHeap == 900)
	assert(string.find(calls[#calls], "Stop$"), "the profiler ends with the capture")
	if answers then
		local core, main = table.unpack(result.slowestScripts)
		assert(#result.slowestScripts == 2 and core.script == "ServerScriptService.Core" and core.msPerFrame == 2.903)
		assert(core.functions[1] == "step:21 2.903" and main.functions[1] == "anonymous:4 0.1")
	else
		assert(result.slowestScripts == nil and string.find(result.scriptsMissing, "did not answer", 1, true))
	end
	local snapshot = api.snapshot()
	assert(snapshot.timingsMs.HeartbeatTime == 4 and snapshot.timingsMs.FrameTime == nil)
	assert(snapshot.unavailable ~= nil, "render numbers a server lacks are named once")
end
print("Performance: one capture names frames, scripts and memory")
