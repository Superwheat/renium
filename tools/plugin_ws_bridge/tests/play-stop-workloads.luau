local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")

local calls = {}
local running = true
local endTestWorks = true
local testService = {
	EndTest = function()
		table.insert(calls, "EndTest")
		if not endTestWorks then
			error("EndTest: can only be called from the server DataModel of a running Studio play session")
		end
		running = false
	end,
}
local services = {
	StudioTestService = setmetatable({}, {
		__index = function(_, key)
			return if key == "EditModeActive" then not running else testService[key]
		end,
		__newindex = function()
			table.insert(calls, "EditModeActive")
		end,
	}),
	RunService = {
		IsEdit = function() return not running end,
		IsRunning = function() return running end,
		IsClient = function() return false end,
		IsServer = function() return true end,
		IsStudio = function() return true end,
		Stop = function()
			table.insert(calls, "RunService.Stop")
			running = false
		end,
	},
	HttpService = { GenerateGUID = function() return "guid" end },
	Players = { GetPlayers = function() return {} end, GetChildren = function() return {} end },
}
local anyMember = setmetatable({ Connect = function() return { Disconnect = function() end } end }, {
	__call = function() return {} end,
})
local anyService = setmetatable({}, { __index = function() return anyMember end })
local codec = {}
local RuntimeApi = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeRuntimeApi.module.luau"), {
	environment = {
		game = {
			GetService = function(_, name) return services[name] or anyService end,
			GetAttribute = function() return nil end,
			SetAttribute = function() end,
		},
		workspace = {},
		Enum = roblox.Enum,
		script = { Parent = { BridgeValueCodec = codec } },
		task = {
			spawn = function(callback, ...) callback(...) end,
			defer = function(callback, ...) callback(...) end,
			wait = function() return 0 end,
			delay = function() end,
			cancel = function() end,
		},
		require = function(module)
			assert(module == codec)
			return module
		end,
	},
})()
local api = RuntimeApi.create({}, {
	runtimeId = "test-server",
	bridgeRole = "play-server",
	assertRequestLeaseActive = function() end,
	assertSessionOwnership = function() end,
})

local function stop()
	calls = {}
	running = true
	api.startStopPlay({ stop = true, waitForStopped = false })
	return table.concat(calls, ",")
end

assert(stop() == "EndTest", `a working EndTest is the only stop call, got {table.concat(calls, ",")}`)
endTestWorks = false
assert(stop() == "EndTest,EditModeActive,RunService.Stop", `a refused EndTest falls back, got {table.concat(calls, ",")}`)
print("Play stop leaves the game's close callbacks alone")
